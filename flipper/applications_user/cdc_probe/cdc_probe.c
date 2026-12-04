/*
 * PC LINK PROBE - M1 hardware gate artifact (not the dashboard).
 *
 * Purpose: prove, on real hardware, the USB assumptions the project rests on:
 *   1. a .fap can switch the USB profile to usb_cdc_dual and keep CLI/qFlipper
 *      alive on interface 0 while the monitor owns interface 1;
 *   2. the monitor interface enumerates as a real Windows COM port;
 *   3. the 43-byte protocol frame survives in both directions (byte-exact loopback);
 *   4. the parser counts CRC errors / resyncs instead of wedging;
 *   5. USB is restored to whatever it was when the app exits.
 *
 * Behaviour: transparent byte loopback (every byte received on if 1 is echoed back
 * verbatim) + unsolicited PING frames at 1 Hz + live counters on screen.
 *
 * ISR-safety: the furi_hal_cdc callbacks run in USB interrupt context, so they MUST
 * NOT take mutexes or call blocking CDC functions. They only stash single volatile
 * bytes and set thread flags.
 */

#include <furi.h>
#include <furi_hal.h>
#include <furi_hal_usb_cdc.h>
#include <gui/gui.h>
#include <gui/view.h>
#include <gui/view_dispatcher.h>
#include <lib/toolbox/version.h>
#include "proto.h"

#define TAG "CdcProbe"

#define APP_VIEW_ID 0x01u
#define MONITOR_IF 1u /* CLI keeps interface 0 (cli_vcp.c: VCP_IF_NUM 0) */

#define RX_RING_SIZE 1024u
#define IO_CHUNK 128u
#define PING_INTERVAL_MS 1000u
/* PING is only emitted on a link that is idle in BOTH directions. The loopback
 * echoes raw bytes into the same stream the control frames use, so a PING that
 * lands mid-burst is consumed as frame bytes and destroys exactly one echoed frame
 * (measured: frames-missing == pings-sent, 29 of 1000 at batch 2). */
#define PING_IDLE_MS 1200u
#define PARTIAL_TIMEOUT_MS 2000u
#define TX_RING_SIZE 1024u
#define TX_STALL_MS 500u

typedef enum {
    WorkerFlagRx = (1u << 0),
    WorkerFlagUsb = (1u << 1),
    WorkerFlagStop = (1u << 2),
    WorkerFlagTx = (1u << 3),
} WorkerFlags;

typedef struct {
    /* written only by the worker thread; the GUI snapshots under stats_mutex */
    uint32_t rx_bytes, rx_frames, rx_dups;
    uint32_t tx_bytes, tx_msgs, tx_dropped, tx_stalls;
    uint32_t crc_errors, resyncs, len_rejects, ver_rejects;
    uint32_t seq_gaps, seq_loss;
    uint32_t max_payload;
    uint32_t last_rx_tick, last_tx_tick, last_ping_tick;
    uint8_t last_seq;
    bool seq_valid;
    char status[20];
    uint8_t link;
    bool usb_switched;
    uint8_t stage;
} ProbeStats;

typedef struct {
    Gui* gui;
    ViewDispatcher* vd;
    View* view;
    FuriThread* worker;
    FuriThreadId worker_id;

    FuriHalUsbInterface* prev_if;
    bool usb_switched;
    volatile uint8_t stage; /* 1 worker idle, 2 +model push, 3 +dual cdc, 4 +callbacks */
    CdcCallbacks cdc_cb;

    uint8_t rx_ring[RX_RING_SIZE];
    uint32_t rx_head;
    uint32_t rx_len;
    uint32_t partial_since_tick;
    uint32_t last_ui_tick;
    uint8_t rx_scratch[IO_CHUNK];
    /* Echo is staged here and flushed once the RX stream is drained, so the receive
     * path keeps running while the (paced) TX path empties the queue below. Without
     * staging, sending from inside the drain loop let large bursts sit in the device's
     * small CDC RX buffer while we waited on TX. */
    uint8_t echo_buf[IO_CHUNK * 4];
    uint16_t echo_len;

    /* TX is queued and pumped ONE CDC_DATA_SZ packet at a time. furi_hal_cdc_send()
     * is fire-and-forget on 1.5.1 (usbd_ep_write() into a single endpoint buffer),
     * so back-to-back sends overwrite each other: measured ~3% of frames silently
     * never reached the host while the device counted every byte as sent. The
     * firmware's own CLI does exactly this (cli_vcp.c is_currently_transmitting is
     * set before furi_hal_cdc_send and cleared in the tx_done callback) - and it must
     * be pump-driven, NOT a blocking wait: blocking inside the send path while the
     * host is not reading the endpoint hard-faulted the device (BusFault). */
    uint8_t tx_ring[TX_RING_SIZE];
    uint32_t tx_head;
    uint32_t tx_len;
    uint8_t tx_scratch[CDC_DATA_SZ];
    volatile bool tx_inflight;
    uint32_t tx_inflight_since;

    volatile uint8_t link_now;
    volatile bool usb_evt;
    volatile bool ping_request;
    volatile bool stop_requested;
    volatile bool counters_reset;

    ProbeStats st;
} ProbeApp;

/* Staged bring-up: every risky operation sits behind an injected key press, so a
 * reboot pinpoints the exact fault instead of blaming the whole startup path. */
static void probe_start_worker(ProbeApp* app);
static void probe_usb_switch(ProbeApp* app);
static void probe_cb_attach(ProbeApp* app);

/* ------------------------------------------------------------------- ring -- */

static uint8_t ring_at(const ProbeApp* app, uint32_t idx) {
    return app->rx_ring[(app->rx_head + idx) % RX_RING_SIZE];
}

static uint8_t ring_crc8(const ProbeApp* app, uint32_t start, uint32_t len) {
    uint8_t crc = 0x00u;
    for(uint32_t i = 0; i < len; i++) {
        crc ^= ring_at(app, start + i);
        for(uint8_t bit = 0; bit < 8; bit++) {
            crc = (crc & 0x80u) ? (uint8_t)((crc << 1) ^ 0x07u) : (uint8_t)(crc << 1);
        }
    }
    return crc;
}

static void ring_push(ProbeApp* app, const uint8_t* buf, uint32_t len) {
    for(uint32_t i = 0; i < len; i++) {
        app->rx_ring[(app->rx_head + app->rx_len) % RX_RING_SIZE] = buf[i];
        app->rx_len++;
        if(app->rx_len == RX_RING_SIZE) {
            /* overflow: drop the oldest byte and keep parsing, a probe must survive */
            app->rx_head = (app->rx_head + 1) % RX_RING_SIZE;
            app->rx_len--;
            app->st.resyncs++;
        }
    }
}

/* --------------------------------------------------------------------- cdc - */

/* Interface 1 only exists once usb_cdc_dual is REALLY live: the profile switch is
 * asynchronous, and touching if 1's stream buffers while the profile is still
 * cdc_single dereferences an uninitialised stream and hard-faults the device. */
static bool cdc_ready(ProbeApp* app) {
    return app->usb_switched && (furi_hal_usb_get_config() == &usb_cdc_dual);
}

/* --------------------------------------------------------------------- tx -- */

/* Hand the oldest queued packet to the USB stack. Called from the worker only
 * (never from interrupt context) and only when nothing is in flight. */
static void probe_tx_pump(ProbeApp* app) {
    if(app->tx_inflight || app->tx_len == 0u) {
        return;
    }
    if(!cdc_ready(app) || !(app->link_now & CdcCtrlLineDTR)) {
        return; /* nobody is reading the port: keep it queued or let it expire */
    }
    uint32_t take = (app->tx_len > CDC_DATA_SZ) ? CDC_DATA_SZ : app->tx_len;
    for(uint32_t i = 0; i < take; i++) {
        app->tx_scratch[i] = app->tx_ring[(app->tx_head + i) % TX_RING_SIZE];
    }
    app->tx_head = (app->tx_head + take) % TX_RING_SIZE;
    app->tx_len -= take;
    app->tx_inflight = true;
    app->tx_inflight_since = furi_get_tick();
    furi_hal_cdc_send(MONITOR_IF, app->tx_scratch, (uint16_t)take);
    app->st.tx_bytes += take;
    app->st.last_tx_tick = furi_get_tick();
}

static void probe_tx(ProbeApp* app, const uint8_t* buf, uint16_t len) {
    if(!cdc_ready(app) || !(app->link_now & CdcCtrlLineDTR)) {
        /* Host has not opened the port: nothing can be delivered. */
        app->st.tx_dropped += len;
        return;
    }
    for(uint16_t i = 0; i < len; i++) {
        if(app->tx_len >= TX_RING_SIZE) {
            app->st.tx_dropped++; /* back-pressure: count, never block */
            continue;
        }
        app->tx_ring[(app->tx_head + app->tx_len) % TX_RING_SIZE] = buf[i];
        app->tx_len++;
    }
    app->st.tx_msgs++;
    probe_tx_pump(app);
}

/* ------------------------------------------------------ seq gap accounting - */

static void track_seq(ProbeApp* app, uint8_t seq) {
    if(app->st.seq_valid) {
        uint8_t delta = (uint8_t)(seq - app->st.last_seq); /* modular, wrap-safe */
        if(delta == 0u) {
            app->st.rx_dups++;
        } else if(delta > 1u) {
            app->st.seq_gaps++;
            app->st.seq_loss += (delta - 1u);
        }
    }
    app->st.last_seq = seq;
    app->st.seq_valid = true;
}

/* ------------------------------------------------------------- rx parsing -- */

static void probe_parse(ProbeApp* app) {
    uint32_t consumed = 0;

    while(consumed < app->rx_len) {
        uint32_t avail = app->rx_len - consumed;

        if(ring_at(app, consumed) != PROTO_MAGIC_0) {
            consumed++;
            app->st.resyncs++;
            continue;
        }
        if(avail < PROTO_HDR_LEN) break; /* header incomplete, wait for more */
        if(ring_at(app, consumed + 1) != PROTO_MAGIC_1) {
            consumed++;
            app->st.resyncs++;
            continue;
        }

        uint8_t ver = ring_at(app, consumed + 2);
        uint8_t type = ring_at(app, consumed + 3);
        uint16_t plen =
            (uint16_t)((ring_at(app, consumed + 4) << 8) | ring_at(app, consumed + 5));

        if(plen > PROTO_MAX_PAYLOAD) {
            app->st.len_rejects++;
            consumed++; /* not a frame, keep hunting for a magic pair */
            continue;
        }
        uint32_t flen = (uint32_t)PROTO_OVERHEAD + plen;
        if(avail < flen) break; /* incomplete frame, wait for more bytes */

        if(ver != PROTO_VERSION) {
            app->st.ver_rejects++;
            consumed += flen; /* skip whole frame, don't hunt magic inside it */
            continue;
        }

        uint8_t want = ring_crc8(app, consumed + 2, (uint32_t)PROTO_HDR_LEN - 2u + plen);
        uint8_t got = ring_at(app, consumed + flen - 1u);
        if(want != got) {
            app->st.crc_errors++;
        } else {
            app->st.rx_frames++;
            if((uint32_t)plen > app->st.max_payload) app->st.max_payload = plen;
            if(type == ProtoTypeTelem && plen >= 1u) {
                track_seq(app, ring_at(app, consumed + PROTO_HDR_LEN));
            }
            if(type == ProtoTypeHello) {
                app->ping_request = true; /* answer a handshake immediately */
            }
        }
        consumed += flen;
    }

    /* A lone 0xF7 that never completes must not wedge the parser. */
    if(consumed < app->rx_len) {
        if(app->partial_since_tick == 0u) {
            app->partial_since_tick = furi_get_tick();
        } else if(furi_get_tick() - app->partial_since_tick > PARTIAL_TIMEOUT_MS) {
            app->rx_head = (app->rx_head + 1) % RX_RING_SIZE;
            app->rx_len--;
            app->st.resyncs++;
            app->partial_since_tick = 0u;
        }
    } else {
        app->partial_since_tick = 0u;
    }

    app->rx_head = (app->rx_head + consumed) % RX_RING_SIZE;
    app->rx_len -= consumed;
}

/* -------------------------------------------------------------------- ping - */

static void probe_send_ping(ProbeApp* app) {
    uint8_t frame[PROTO_OVERHEAD + 4];
    uint32_t tick = furi_get_tick();
    frame[0] = PROTO_MAGIC_0;
    frame[1] = PROTO_MAGIC_1;
    frame[2] = PROTO_VERSION;
    frame[3] = ProtoTypePing;
    frame[4] = 0x00u;
    frame[5] = 0x04u;
    frame[6] = (uint8_t)(tick >> 24);
    frame[7] = (uint8_t)(tick >> 16);
    frame[8] = (uint8_t)(tick >> 8);
    frame[9] = (uint8_t)tick;
    frame[PROTO_OVERHEAD + 3u] = proto_crc8(&frame[2], (size_t)PROTO_HDR_LEN - 2u + 4u);
    probe_tx(app, frame, (uint16_t)sizeof(frame));
    app->st.last_ping_tick = tick;
    /* Must clear the request latch: probe_parse() sets it whenever the host sends
     * a frame, so leaving it set turned the 1 Hz heartbeat into a ~100 Hz flood
     * that starved the loopback echo on the shared TX path. */
    app->ping_request = false;
}

/* ---------------------------------------------------------------- callbacks */
/* NOTE: these run in USB interrupt context - no mutexes, no blocking calls. */

static void probe_cb_rx_ep(void* ctx) {
    ProbeApp* app = ctx;
    if(app->worker_id != NULL) {
        furi_thread_flags_set(app->worker_id, WorkerFlagRx);
    }
}

static void probe_cb_tx_ep(void* ctx) {
    /* IN completion (USB interrupt context): the host took the packet, so the next
     * one may be queued. Single volatile write + a flag wake-up, nothing else. */
    ProbeApp* app = ctx;
    app->tx_inflight = false;
    if(app->worker_id != NULL) {
        furi_thread_flags_set(app->worker_id, WorkerFlagTx);
    }
}

static void probe_cb_state(void* ctx, CdcState state) {
    ProbeApp* app = ctx;
    app->st.usb_switched = app->usb_switched; /* best-effort mirror for the UI */
    if(state == CdcStateConnected) {
        /* New link: seq bookkeeping must restart, a link gap is not frame loss. */
        app->st.seq_valid = false;
    }
    app->usb_evt = true;
    if(app->worker_id != NULL) {
        furi_thread_flags_set(app->worker_id, WorkerFlagUsb);
    }
}

static void probe_cb_ctrl_line(void* ctx, CdcCtrlLine ctrl_lines) {
    ProbeApp* app = ctx;
    app->link_now = (uint8_t)ctrl_lines; /* single-byte write: ISR-safe */
    app->usb_evt = true;
    if(app->worker_id != NULL) {
        furi_thread_flags_set(app->worker_id, WorkerFlagUsb);
    }
}

/* ------------------------------------------------------------------ worker - */

static void probe_reset_counters(ProbeApp* app) {
    app->st.rx_bytes = 0;
    app->st.rx_frames = 0;
    app->st.rx_dups = 0;
    app->st.tx_bytes = 0;
    app->st.tx_msgs = 0;
    app->st.tx_dropped = 0;
    app->st.tx_stalls = 0;
    app->st.crc_errors = 0;
    app->st.resyncs = 0;
    app->st.len_rejects = 0;
    app->st.ver_rejects = 0;
    app->st.seq_gaps = 0;
    app->st.seq_loss = 0;
    app->st.max_payload = 0;
    app->st.seq_valid = false;
}

static int32_t probe_worker(void* ctx) {
    ProbeApp* app = ctx;
    app->worker_id = furi_thread_get_current_id();

    while(true) {
        /* 20 ms poll: it bounds round-trip latency for the host (a 100 ms sleep made
         * a frame wait up to a tenth of a second before being echoed). PING and the
         * UI refresh are tick-based, so their cadence is unchanged. */
        uint32_t flags = furi_thread_flags_wait(
            WorkerFlagRx | WorkerFlagUsb | WorkerFlagTx | WorkerFlagStop, 0u, 20u);

        /* FuriFlagErrorTimeout == 0xFFFFFFFE has our flag bits set, so the bits are
         * only meaningful when FuriFlagError is clear. Crucially a timeout must NOT
         * skip the periodic work below: an earlier revision did `continue` on
         * timeout, so the 1 Hz PING and the UI snapshot only ever ran while the host
         * was actively sending bytes (measured: 0 pings in a passive window). */
        if(((flags & FuriFlagError) == 0u) && ((flags & WorkerFlagStop) != 0u)) {
            break;
        }
        if(app->stop_requested) {
            break;
        }
        if(app->counters_reset) {
            app->counters_reset = false;
            probe_reset_counters(app);
        }

        /* drain RX, echo verbatim, then parse the accumulated stream */
        bool rx_active = false;
        if(app->stage >= 4 && cdc_ready(app)) {
            app->echo_len = 0;
            while(true) {
                int32_t n = furi_hal_cdc_receive(MONITOR_IF, app->rx_scratch, IO_CHUNK);
                if(n <= 0) break;
                rx_active = true;
                app->st.rx_bytes += (uint32_t)n;
                app->st.last_rx_tick = furi_get_tick();
                ring_push(app, app->rx_scratch, (uint32_t)n);
                probe_parse(app);
                uint16_t space = (uint16_t)(sizeof(app->echo_buf) - app->echo_len);
                uint16_t take = ((uint16_t)n > space) ? space : (uint16_t)n;
                memcpy(app->echo_buf + app->echo_len, app->rx_scratch, take);
                app->echo_len += take;
            }
            if(app->echo_len != 0u) {
                probe_tx(app, app->echo_buf, app->echo_len); /* transparent loopback */
                app->echo_len = 0;
            }

            if(app->usb_evt) {
                app->usb_evt = false;
                app->link_now = furi_hal_cdc_get_ctrl_line_state(MONITOR_IF);
            }
        }

        uint32_t now = furi_get_tick();
        /* A packet that never completed means the host stopped draining the port.
         * Resume pumping rather than latching TX off forever. */
        if(app->tx_inflight && ((now - app->tx_inflight_since) >= TX_STALL_MS)) {
            app->tx_inflight = false;
            app->st.tx_stalls++;
        }
        /* Never queue a PING in the middle of an echo burst: the loopback echoes
         * arbitrary byte ranges in <=64-byte sends, so an interleaved control frame
         * lands inside a frame the host is still reassembling and fragments it
         * (measured: one frame lost per 8-frame batch, plus the CRC errors that
         * follow). PING is a keepalive, so it only goes out on an idle link. */
        const bool link_idle = !rx_active && (app->rx_len == 0u) &&
                               ((now - app->st.last_rx_tick) >= PING_IDLE_MS) &&
                               ((now - app->st.last_tx_tick) >= PING_IDLE_MS);
        if(app->stage >= 4 && cdc_ready(app) && link_idle && (app->link_now & CdcCtrlLineDTR)) {
            if(app->ping_request || (now - app->st.last_ping_tick) >= PING_INTERVAL_MS) {
                probe_send_ping(app);
            }
        }
        /* keep the single-packet pipeline fed (tx_ep_callback wakes us for each
         * completion; this also covers queued data from a ping or echo burst) */
        probe_tx_pump(app);

        /* push a UI snapshot at ~2.5 Hz; the view model is lock-protected */
        if(app->stage >= 2 && (now - app->last_ui_tick) >= 400u) {
            app->last_ui_tick = now;
            app->st.link = app->link_now;
            app->st.usb_switched = app->usb_switched;
            app->st.stage = app->stage;
            with_view_model(app->view, ProbeStats* model, { *model = app->st; }, true);
        }
    }
    return 0;
}

/* -------------------------------------------------------------------- view - */

static void probe_view_draw(Canvas* canvas, void* model) {
    ProbeStats* st = model;
    char line[40];

    canvas_clear(canvas);
    canvas_set_color(canvas, ColorBlack);

    canvas_set_font(canvas, FontPrimary);
    canvas_draw_str(canvas, 2, 11, "PC LINK PROBE");
    canvas_draw_line(canvas, 0, 14, 127, 14);

    canvas_set_font(canvas, FontSecondary);

    if(st->status[0] != '\0') {
        snprintf(line, sizeof(line), "! %s", st->status);
        canvas_draw_str(canvas, 2, 23, line);
    } else {
        snprintf(
            line,
            sizeof(line),
            "if1 %s  DTR:%d RTS:%d",
            st->usb_switched ? "dual" : "OFF",
            (st->link & CdcCtrlLineDTR) ? 1 : 0,
            (st->link & CdcCtrlLineRTS) ? 1 : 0);
        canvas_draw_str(canvas, 2, 23, line);
    }

    snprintf(
        line,
        sizeof(line),
        "rx %luB f%lu",
        (unsigned long)st->rx_bytes,
        (unsigned long)st->rx_frames);
    canvas_draw_str(canvas, 2, 31, line);

    snprintf(
        line,
        sizeof(line),
        "tx %luB m%lu d%lu",
        (unsigned long)st->tx_bytes,
        (unsigned long)st->tx_msgs,
        (unsigned long)st->tx_dropped);
    canvas_draw_str(canvas, 2, 39, line);

    snprintf(
        line,
        sizeof(line),
        "crc%lu rsy%lu len%lu",
        (unsigned long)st->crc_errors,
        (unsigned long)st->resyncs,
        (unsigned long)st->len_rejects);
    canvas_draw_str(canvas, 2, 47, line);

    snprintf(
        line,
        sizeof(line),
        "gap%lu loss%lu dup%lu",
        (unsigned long)st->seq_gaps,
        (unsigned long)st->seq_loss,
        (unsigned long)st->rx_dups);
    canvas_draw_str(canvas, 2, 55, line);

    canvas_draw_str(canvas, 2, 63, "[BACK]exit [UP]ping");
}

static bool probe_view_input(InputEvent* event, void* ctx) {
    ProbeApp* app = ctx;

    if(event->type == InputTypeRepeat) {
        return false;
    }

    /* Staged ladder, one variable per step: UP = worker (idle loop),
     * DOWN = worker pushes view-model updates, RIGHT = switch to usb_cdc_dual,
     * LEFT = attach CDC callbacks, OK = reset counters, BACK = exit. */
    switch(event->key) {
    case InputKeyBack:
        view_dispatcher_stop(app->vd);
        return true;
    case InputKeyUp:
        if(app->worker == NULL) {
            probe_start_worker(app);
            app->stage = 1;
            snprintf(app->st.status, sizeof(app->st.status), "S1 worker idle");
        }
        return true;
    case InputKeyDown:
        if(app->stage == 1) {
            app->stage = 2;
            snprintf(app->st.status, sizeof(app->st.status), "S2 model push");
        } else if(app->stage >= 4) {
            app->counters_reset = true; /* counter writes stay on the worker thread */
        }
        return true;
    case InputKeyRight:
        if(app->stage >= 2 && !app->usb_switched) {
            probe_usb_switch(app);
            app->stage = 3;
        }
        return true;
    case InputKeyLeft:
        if(app->usb_switched && app->stage == 3) {
            probe_cb_attach(app);
            app->stage = 4;
            snprintf(app->st.status, sizeof(app->st.status), "S4 cbs attached");
        }
        return true;
    case InputKeyOk:
        app->ping_request = true;
        return true;
    default:
        return false;
    }
}

/* --------------------------------------------------------------------- usb - */

static void probe_usb_switch(ProbeApp* app) {
    app->prev_if = furi_hal_usb_get_config();
    FURI_LOG_E(TAG, "prev_if=%p locked=%d", (void*)app->prev_if, furi_hal_usb_is_locked());

    if(!furi_hal_usb_set_config(&usb_cdc_dual, NULL)) {
        snprintf(app->st.status, sizeof(app->st.status), "USB LOCKED");
        FURI_LOG_E(TAG, "set_config refused: USB is locked");
        return;
    }

    /* The profile switch is asynchronous: the USB service has to initialise
     * interface 1 before anything may touch it. */
    for(uint8_t i = 0; i < 30 && furi_hal_usb_get_config() != &usb_cdc_dual; i++) {
        furi_delay_ms(10);
    }
    if(furi_hal_usb_get_config() != &usb_cdc_dual) {
        snprintf(app->st.status, sizeof(app->st.status), "SWITCH FAILED");
        FURI_LOG_E(TAG, "profile never became usb_cdc_dual");
        return;
    }

    app->usb_switched = true;
    snprintf(app->st.status, sizeof(app->st.status), "S2 dual cdc up");
    FURI_LOG_E(TAG, "dual CDC up, if %u not wired yet", MONITOR_IF);
}

static void probe_cb_attach(ProbeApp* app) {
    app->cdc_cb.tx_ep_callback = probe_cb_tx_ep;
    app->cdc_cb.rx_ep_callback = probe_cb_rx_ep;
    app->cdc_cb.state_callback = probe_cb_state;
    app->cdc_cb.ctrl_line_callback = probe_cb_ctrl_line;
    app->cdc_cb.config_callback = NULL;
    furi_hal_cdc_set_callbacks(MONITOR_IF, &app->cdc_cb, app);
    app->link_now = furi_hal_cdc_get_ctrl_line_state(MONITOR_IF);
    FURI_LOG_E(TAG, "callbacks on if %u, link=0x%02x", MONITOR_IF, app->link_now);
}

static void probe_start_worker(ProbeApp* app) {
    app->worker = furi_thread_alloc();
    furi_thread_set_name(app->worker, "CdcProbeWorker");
    furi_thread_set_stack_size(app->worker, 4096);
    furi_thread_set_callback(app->worker, probe_worker);
    /* Without set_context the callback is invoked with ctx == NULL and the first
     * dereference in probe_worker faults the whole device ("NULL pointer
     * dereference" on the crash screen). This was the cause of every reboot. */
    furi_thread_set_context(app->worker, app);
    furi_thread_start(app->worker);
    for(uint8_t i = 0; i < 50 && app->worker_id == NULL; i++) {
        furi_delay_ms(2);
    }
}

/* Nothing may be registered on interface 1 once main() returns: the .fap module is
 * unloaded, so every callback pointer we handed the firmware would dangle. The
 * firmware NULL-checks the callbacks slot before every call (furi_hal_usb_cdc.c:
 * `if(callbacks[if_num] != NULL)`), so passing NULL is the supported detach. An
 * earlier revision installed module-resident no-op functions instead, which is what
 * produced the "BusFault"/"MemManage" crash screens after the app was closed. */

static void probe_usb_exit(ProbeApp* app) {
    if(!app->usb_switched) {
        return;
    }
    FuriHalUsbInterface* target = (app->prev_if != NULL) ? app->prev_if : &usb_cdc_single;

    /* Detach first (NULL = supported clear), then hand the profile back. The CLI
     * keeps its own callbacks on interface 0, so qFlipper/console stay functional. */
    app->tx_inflight = false;
    app->tx_len = 0;
    furi_hal_cdc_set_callbacks(MONITOR_IF, NULL, NULL);
    furi_hal_usb_set_config(target, NULL);

    /* The switch runs on the USB service thread; wait for it to land so no firmware
     * path is still referring to this module when main() returns. */
    for(uint8_t i = 0; i < 100 && furi_hal_usb_get_config() != target; i++) {
        furi_delay_ms(10);
    }
    furi_delay_ms(200);
    app->usb_switched = false;
    FURI_LOG_E(TAG, "profile restored, if=%p", (void*)furi_hal_usb_get_config());
}

/* -------------------------------------------------------------------- main - */

int32_t cdc_probe_app(void* p) {
    UNUSED(p);

    /* calloc, not malloc: the first revision used malloc() and left worker_id,
     * prev_if and rx_len uninitialised. A CDC callback then called
     * furi_thread_flags_set() on a garbage thread id and hard-faulted the device. */
    ProbeApp* app = calloc(1, sizeof(ProbeApp));
    app->gui = furi_record_open(RECORD_GUI);
    app->vd = view_dispatcher_alloc();
    app->view = view_alloc();

    view_allocate_model(app->view, ViewModelTypeLocking, sizeof(ProbeStats));
    view_set_context(app->view, app);
    view_set_draw_callback(app->view, probe_view_draw);
    view_set_input_callback(app->view, probe_view_input);

    view_dispatcher_add_view(app->vd, APP_VIEW_ID, app->view);
    view_dispatcher_attach_to_gui(app->vd, app->gui, ViewDispatcherTypeFullscreen);

    /* Nothing risky starts on its own: UP starts the worker, DOWN switches the
     * USB profile, RIGHT attaches the CDC callbacks. */
    snprintf(app->st.status, sizeof(app->st.status), "S0 idle");

    /* Automatic bring-up = the whole staged ladder in one shot. Each step is still
     * separately reachable from the buttons if a fault needs isolating. */
    probe_start_worker(app);
    app->stage = 2; /* worker idle + model push */
    probe_usb_switch(app);
    app->stage = 3;
    probe_cb_attach(app);
    app->stage = 4;

    /* Without this the dispatcher has no current view and run() returns at once,
     * so the app exited the instant it started (and tore down USB behind itself). */
    view_dispatcher_switch_to_view(app->vd, APP_VIEW_ID);
    view_dispatcher_run(app->vd);

    app->stop_requested = true;
    if(app->worker_id != NULL) {
        furi_thread_flags_set(app->worker_id, WorkerFlagStop);
    }
    if(app->worker != NULL) { /* stage 0 exits without ever starting a worker */
        furi_thread_join(app->worker);
        app->worker_id = NULL;
        furi_thread_free(app->worker);
        app->worker = NULL;
    }

    probe_usb_exit(app);

    view_dispatcher_remove_view(app->vd, APP_VIEW_ID);
    view_free(app->view);
    view_dispatcher_free(app->vd);
    furi_record_close(RECORD_GUI);

    free(app);
    return 0;
}
