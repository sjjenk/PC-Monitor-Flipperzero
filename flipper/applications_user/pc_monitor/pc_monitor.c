/*
 * PC MONITOR - M5 product-shaped monitor app (successor to the throwaway probe).
 *
 * It owns USB CDC interface 1 under usb_cdc_dual, leaves the stock CLI on interface 0
 * (qFlipper/console stay usable), decodes the 43-byte protocol frames the PC sends,
 * and renders them on screen. Until M2/M3 supply real numbers it also EMITS a
 * placeholder TELEM frame at exactly 1 Hz so the host side can be validated before
 * the collector exists; src_flags says loudly that the values are not measurements.
 *
 * Everything below that touches USB is copied from cdc_probe, which passed gate G1 on
 * this device (10,000 frames, 0 mismatched batches, no crash). Do not "improve" it:
 *   - furi_hal_cdc_send() is fire-and-forget on 1.5.1, so TX is queued and pumped ONE
 *     CDC_DATA_SZ packet at a time, the next packet being released by tx_ep_callback.
 *     A blocking wait inside the send path hard-faulted the device (BusFault).
 *   - interface 1 does not exist until furi_hal_usb_get_config() really is
 *     usb_cdc_dual; the profile switch is asynchronous.
 *   - callbacks run in USB interrupt context: one volatile write + a thread flag only.
 *   - on exit the callbacks MUST be cleared with NULL, because the .fap module is
 *     unloaded the moment main() returns and firmware calls the slot unconditionally.
 *
 * This app builds against SDK 1.5.1 (API 88.2). tools/fap_meta.py refuses to let a
 * build whose embedded api_version does not match the device through, which is the
 * "Outdated App" failure mode this project hit with a third-party .fap stamped 87.1.
 */

#include <furi.h>
#include <furi/core/thread_list.h>
#include <furi_hal.h>
#include <furi_hal_usb_cdc.h>
#include <gui/gui.h>
#include <gui/view.h>
#include <gui/view_dispatcher.h>
#include "proto.h"

#define TAG "PcMonitor"

/* View ids are part of the diagnostic contract: PING[0] reports them and the hardware
 * gates assert 1 <-> 2, so the numbers stay fixed even though the names changed. */
#define VIEW_DASH 0x01u
#define VIEW_STRATA 0x02u
#define MONITOR_IF 1u /* CLI keeps interface 0 (cli_vcp.c: VCP_IF_NUM 0) */

#define RX_RING_SIZE 512u /* only host commands come in; the PC->Flipper rate is ~2 Hz */
#define IO_CHUNK 128u
#define TX_RING_SIZE 1024u
#define TX_STALL_MS 500u
#define TELEM_INTERVAL_MS 1000u
#define PING_INTERVAL_MS 1000u
#define STATIC_INTERVAL_MS 10000u
#define UI_REFRESH_MS 400u
#define UISTAT_INTERVAL_MS 10000u /* diagnostic: proves redraws are change-driven */
#define UI_DUMP_MAX 800u /* canvas dumps per run; the plan needs ~20, taps add settle dumps */
#define UI_CAPTURE_COOLDOWN_MS 1500u /* one canvas dump per content change, throttled */
/* Calibration build switch. The framebuffer dump is deliberately RAW bytes, so the host has
 * to know which byte/bit carries which pixel - and that mapping has to be MEASURED, not
 * assumed (three assumed layouts have already produced sheared rasters and meaningless
 * geometry gates). Set to 1 for one throwaway build: the views then paint a known single-
 * pixel pattern instead of the dashboard, and the raw dump identifies the mapping exactly.
 * MUST be 0 for any evidence run - the gates assert on real pixels. */
#define UI_FB_CALIB 0 /* evidence build: paint the real dashboard, never the test pattern */

/* The UITXT markers are how the host ties a captured raster to the exact strings that drew
 * it, so they are logged from inside the view draw - i.e. on the firmware's GuiSrv thread,
 * whose 2044 B stack this app cannot size (measured: SCRE/UISTACK watermark 908 B there, the
 * same 908 B the firmware thread table reports for GuiSrv). This switch exists to MEASURE
 * what that logging costs the render path; every evidence run keeps it at 1. */
/* Measured with the switch at 0 (same boot, same style-3 pie draws, same dumps): GuiSrv
 * high-water 1072 B free quiet vs 908 B loud, so the markers cost ~164 B of the render
 * path. Kept on: that is what lets a raster be tied to the exact strings that drew it. */
#define UI_TXT_LOG 1
#if UI_TXT_LOG
#define UI_TXT(...) FURI_LOG_I(TAG, __VA_ARGS__)
#else
/* Arguments stay referenced (the fit-ladder variables would otherwise be "set but not
 * used"), and the branch is constant-false, so no log call survives codegen. The format
 * string is still type-checked, which is the whole point of routing the markers here. */
#define UI_TXT(...)                    \
    do {                               \
        if(false) {                    \
            FURI_LOG_I(TAG, __VA_ARGS__); \
        }                              \
    } while(false)
#endif

/* Diagnostic PING payload. The payload stays 4 bytes - the frame size is frozen by
 * protocol/v1/protocol.json and the existing M5 assertions read it - only the
 * diagnostic bits inside byte [1] grow. Documented in docs/m5b-ui-redesign.md; the
 * hardware tests read these bytes so that "did the button move the UI" and "is the
 * screen showing a measurement" are measurements instead of opinions.
 *   [0] active view id (1 = dashboard, 2 = strata)
 *   [1] bit0 DTR, bit1 dual-CDC active, bit2 a valid host frame was received,
 *       bit3 all four system metrics are unavailable (the screen shows "--"),
 *       bits5:4 display style (1 percentage, 2 used/total, 3 circular)
 *   [2] consumed input ACTIONS, low byte, free running: exactly one per tap, which is
 *       how the gate proves the RELEASE-edge rule instead of assuming it
 *   [3] type of the last input event + 1 (0 = none ever seen, 1 = press,
 *       2 = release, 3 = repeat) - proves events reach the view callback at all
 */
#define PING_FLAG_DTR (1u << 0)
#define PING_FLAG_DUAL (1u << 1)
#define PING_FLAG_HOST (1u << 2)
#define PING_FLAG_NO_DATA (1u << 3)
#define PING_STYLE_SHIFT 4u
#define PING_STYLE_MASK (0x03u << PING_STYLE_SHIFT)

typedef enum {
    WorkerFlagRx = (1u << 0),
    WorkerFlagUsb = (1u << 1),
    WorkerFlagStop = (1u << 2),
    WorkerFlagTx = (1u << 3),
} WorkerFlags;

/* Offsets come out of the frozen TELEM_FIELD_LIST, never out of magic numbers, so the
 * encoder cannot drift away from protocol/v1/protocol.json. */
#define TELEM_OFFSET(name, off, size) PROTO_OFF_##name = off,
typedef enum {
    TELEM_FIELD_LIST(TELEM_OFFSET)
} TelemOffset;
#undef TELEM_OFFSET

/* Counting the same table needs its own named macro that is STILL defined when the
 * sum macro is expanded (pitfall 2 from M1: a throwaway 'X' that gets #undef'd first
 * expands to nothing but literal X(...) tokens). */
#define TELEM_ONE(name, off, size) +1
#define TELEM_FIELD_COUNT (0 TELEM_FIELD_LIST(TELEM_ONE))

_Static_assert(PROTO_OFF_src_flags + 2u == TELEM_PAYLOAD_LEN, "src_flags must end TELEM");
_Static_assert(TELEM_FIELD_COUNT == 19u, "TELEM must have 19 fields");

/* ------------------------------------------------------------------- ui -- */
/* Geometry for the 128x64 panel: one-pixel dividers, no borders, four quadrant cells.
 * Every draw call is kept inside its cell, and tools/ui_capture.py asserts that the
 * two-pixel gutters beside the dividers stay empty - that is the actual proof that
 * nothing bleeds across a quadrant, rather than a claim about the layout code. */
#define SCR_W 128u
#define SCR_H 64u
#define HDR_TEXT_X 2u
#define HDR_BASELINE 11u
#define HDR_DIVIDER_Y 13u
#define HDR_RIGHT 125u /* right edge of the status tag */

#define CELL_X_L 2u /* left quadrants own x 2..60 */
#define CELL_X_R 66u /* right quadrants own x 66..125 */
#define CELL_W_L 59u
#define CELL_W_R 60u
#define CELL_Y_TOP 15u /* top row owns y 15..32 */
#define CELL_H_TOP 18u
#define CELL_Y_BOT 35u /* bottom row owns y 35..52 */
#define CELL_H_BOT 18u

#define ROW_DIVIDER_Y 33u
#define COL_DIVIDER_X 63u /* y CELL_Y_TOP .. CELL_Y_BOT+CELL_H_BOT-1 */
#define FOOT_DIVIDER_Y 54u
#define FOOT_BASELINE 62u

/* Strata screen bands */
#define STR_HERO_LABEL_Y 21u
#define STR_HERO_BASE 27u
#define STR_HERO_DIVIDER_Y 29u
#define STR_GRID_TOP 30u
#define STR_ROW_BASE_1 37u
#define STR_ROW_BASE_2 45u
#define STR_ROW_BASE_3 53u

/* A TELEM older than this is not a measurement any more. TELEM runs at 1 Hz, so this
 * already means three frames are missing. Staleness is time-based, never seq-based. */
#define TELEM_STALE_MS 3000u
#define PCT_FULL_X10 1000u

typedef enum {
    StylePercent = 1, /* 42% + horizontal bar */
    StyleUsedTotal = 2, /* 12.4/32 + ratio bar */
    StyleCircular = 3, /* 42% + filled pie */
    StyleCount = 3,
} UiStyle;

typedef struct {
    int32_t x, y, w, h;
} UiCell;

/* Everything the screen is allowed to know. Transport counters are deliberately not
 * in here: they stay in MonitorModel on the worker side where no draw callback can
 * reach them, so the dashboard can never drift back into a debug console. */
typedef struct {
    uint8_t style;

    /* Screen 1: system hardware */
    bool cpu_ok, ram_ok, gpu_ok, vram_ok;
    uint16_t cpu_x10, gpu_x10;
    uint16_t ram_used_mib, ram_total_mib;
    uint16_t vram_used_mib, vram_total_mib;
    bool sys_ram_known; /* lets Strata RAM fall back to "% of system RAM" */

    /* Screen 2: Strata */
    bool tok_ok, sram_ok, sgpu_ok, svram_ok, model_ok, disk_ok;
    uint16_t tok_s_x10, strata_ws_mib, strata_gpu_x10, strata_vram_mib;
    uint16_t strata_rd_kibs, strata_wr_kibs;
    bool strata_vram_total_ok; /* the total is a SYSTEM field: separate gate */

    bool strata_down;
    bool link_live;
    char tag[8]; /* header tag, screen 1: live | no PC | !usb */
    char tag2[8]; /* header tag, screen 2: live | down | no key | no PC */
} UiState;

/* One quadrant, already resolved to what may be shown. */
typedef struct {
    const char* label;
    bool avail;
    bool is_ratio; /* participates in used/total mode */
    uint32_t pct; /* 0..100, meaningful only when avail */
    uint16_t used_mib, total_mib;
} Metric;

/* --------------- M2 per-metric presence bits (protocol.json "src_flags_m2") --
 * These six bits live in the HIGH byte of the 16-bit big-endian src_flags field. They are
 * defined here and NOT in proto.h on purpose: both proto.h copies are frozen (byte-identical,
 * sha256-pinned by tools/m2_baseline.py and checked by `fap_meta.py --check-proto`), so the
 * M2 extension is additive on the host side (protocol/v1/protocol.json) and mirrored locally
 * in this file. Frame layout, payload size (36), CRC and sequence rules are unchanged.
 *
 * A frame with ANY of bits 8..13 set is an "M2 frame": each system metric is then available
 * only if its own presence bit is set (plus the existing range checks and a 0xFFFF
 * rejection). A frame with none of them set is a legacy M5/M5b frame and keeps the exact old
 * rules. The source bits (12, 13) are informational and never grant availability. */
#define SRC_M2_CPU_PRESENT (1u << 8)
#define SRC_M2_RAM_PRESENT (1u << 9)
#define SRC_M2_GPU_PRESENT (1u << 10)
#define SRC_M2_VRAM_PRESENT (1u << 11)
#define SRC_M2_GPU_ADLX (1u << 12)
#define SRC_M2_VRAM_ADLX (1u << 13)
#define SRC_M2_ALL                                                                        \
    (SRC_M2_CPU_PRESENT | SRC_M2_RAM_PRESENT | SRC_M2_GPU_PRESENT | SRC_M2_VRAM_PRESENT | \
     SRC_M2_GPU_ADLX | SRC_M2_VRAM_ADLX)
#define FIELD_SENTINEL 0xFFFFu /* never a measurement in an M2 frame */

static bool src_is_m2_frame(uint16_t src_flags) {
    return (src_flags & SRC_M2_ALL) != 0u;
}

/* --------------- availability: two independent paths (M5b amendment 1) -- */
/* System metrics NEVER consult a Strata flag. A PC whose Strata service is down, or
 * which rejected our bearer key, still shows CPU / RAM / GPU / VRAM. `fresh` already
 * means "a valid inbound TELEM, under TELEM_STALE_MS old, that is NOT the placeholder
 * signature" - see monitor_parse().
 *
 * `m2` says the frame carries the M2 presence bits; `present` is the metric's own bit.
 * For a legacy frame (`m2` false) both are ignored and the M5b behaviour is unchanged. A
 * missing metric never suppresses another: each call looks only at its own bit and values. */
static bool
    system_pct_avail(bool fresh, bool m2, uint16_t src_flags, uint16_t present, uint16_t x10) {
    if(!fresh) {
        return false;
    }
    if(m2) {
        if((src_flags & present) == 0u) {
            return false; /* the host says this metric is not a measurement */
        }
        if(x10 == FIELD_SENTINEL) {
            return false;
        }
    }
    return x10 <= PCT_FULL_X10; /* over-range is a bad reading: reject, never clamp */
}

static bool system_ratio_avail(
    bool fresh,
    bool m2,
    uint16_t src_flags,
    uint16_t present,
    uint16_t used,
    uint16_t total) {
    if(!fresh) {
        return false;
    }
    if(m2) {
        if((src_flags & present) == 0u) {
            return false;
        }
        if(used == FIELD_SENTINEL || total == FIELD_SENTINEL) {
            return false; /* 0xFFFF/0xFFFF would otherwise pass the checks below */
        }
    }
    if(total == 0u) {
        return false; /* no capacity: neither a ratio nor a percentage */
    }
    return used <= total; /* an inconsistent pair is not a measurement */
}

/* Strata metrics carry the Strata health flags on top of the same freshness gate. */
static bool strata_metric_avail(bool fresh, uint16_t src_flags) {
    if(!fresh) {
        return false;
    }
    if(src_flags & SRC_FLAG_STRATA_DOWN) {
        return false;
    }
    if(src_flags & SRC_FLAG_STRATA_NO_KEY) {
        return false; /* every /metrics number is untrustworthy, not just some */
    }
    return true;
}

static bool strata_ratio_avail(bool fresh, uint16_t src_flags, uint16_t used, uint16_t total) {
    if(!strata_metric_avail(fresh, src_flags)) {
        return false;
    }
    if(total == 0u) {
        return false;
    }
    return used <= total;
}

/* ------------------------------------------------------------ formatting -- */
/* The protocol carries MiB; the screen says GB the way Windows does, i.e. GiB. The
 * decimal is dropped when it is .0, so 8192 MiB reads "8" and the cell stays calm. */
static uint32_t gib_x10(uint16_t mib) {
    return ((uint32_t)mib * 10u + 512u) / 1024u;
}

static void fmt_gib_num(char* buf, size_t n, uint16_t mib) {
    uint32_t x = gib_x10(mib);
    if(x % 10u == 0u) {
        snprintf(buf, n, "%lu", (unsigned long)(x / 10u));
    } else {
        snprintf(buf, n, "%lu.%lu", (unsigned long)(x / 10u), (unsigned long)(x % 10u));
    }
}

/* A unit suffix is appended inside the same snprintf: no intermediate buffer that GCC
 * can prove may truncate (-Werror=format-truncation), and no snprintf whose destination
 * is also one of its arguments. A uint16_t MiB count is at most 63.99 GiB, so the
 * fixed-size pieces below always hold. */
static void fmt_gib_num_u(char* buf, size_t n, uint16_t mib, char unit) {
    char num[6];
    fmt_gib_num(num, sizeof(num), mib);
    snprintf(buf, n, "%s%c", num, unit);
}

static void
    fmt_gib_ratio(char* buf, size_t n, uint16_t used, uint16_t total, bool int_only, char unit) {
    char u[6], t[6];
    if(int_only) { /* second rung of the fit ladder */
        snprintf(u, sizeof(u), "%lu", (unsigned long)((gib_x10(used) + 5u) / 10u));
        snprintf(t, sizeof(t), "%lu", (unsigned long)((gib_x10(total) + 5u) / 10u));
    } else {
        fmt_gib_num(u, sizeof(u), used);
        fmt_gib_num(t, sizeof(t), total);
    }
    snprintf(buf, n, "%s/%s%c", u, t, unit);
}

/* Disk throughput: the field is KiB/s, the screen shows MiB/s with one decimal. */
static void fmt_kib(char* buf, size_t n, uint16_t kibs) {
    uint32_t mib_x10 = ((uint32_t)kibs * 10u + 512u) / 1024u;
    if(mib_x10 % 10u == 0u) {
        snprintf(buf, n, "%lu", (unsigned long)(mib_x10 / 10u));
    } else {
        snprintf(buf, n, "%lu.%lu", (unsigned long)(mib_x10 / 10u), (unsigned long)(mib_x10 % 10u));
    }
}

/* Screen-facing percentages. Only called for values that already passed an
 * availability gate, so an over-range or inconsistent pair never reaches them. */
static uint32_t pct_from_x10(uint16_t x10) {
    return ((uint32_t)x10 + 5u) / 10u;
}

static uint32_t pct_of_ratio(uint16_t used, uint16_t total) {
    if(total == 0u) {
        return 0u;
    }
    return (uint32_t)(((uint32_t)used * 100u) / (uint32_t)total);
}

/* ------------------------------------------------------------- primitives -- */
/* Right-aligning the measurements is what makes the four quadrants read as one grid
 * instead of four independent labels. */
static void text_right(Canvas* canvas, int32_t right, int32_t baseline, const char* txt) {
    canvas_draw_str(canvas, right - (int32_t)canvas_string_width(canvas, txt), baseline, txt);
}

/* Horizontal usage bar. Unavailable draws a dashed middle row, so a missing value can
 * never be read as a valid 0% (which is an empty frame). */
static void draw_bar(Canvas* canvas, const UiCell* cell, uint32_t pct, bool avail) {
    const int32_t x = cell->x;
    const int32_t y = cell->y + 13;
    const int32_t w = cell->w;
    const int32_t h = 5;

    canvas_draw_frame(canvas, x, y, w, h);
    if(!avail) {
        for(int32_t i = x + 2; i < x + w - 2; i += 2) {
            canvas_draw_dot(canvas, i, y + h / 2);
        }
        return;
    }
    if(pct == 0u) {
        return; /* 0% = outline only */
    }
    const int32_t inner = w - 2;
    int32_t fill = (int32_t)((inner * (int32_t)pct) / 100);
    if(fill < 1) {
        fill = 1; /* 1% has to be visible */
    }
    if(fill > inner) {
        fill = inner;
    }
    canvas_draw_box(canvas, x + 1, y + 1, fill, h - 2);
}

/* 5 degree lookup table, sin/cos scaled by 64. .rodata only: 144 bytes, no allocation,
 * no recursion, no float. */
#define PIE_STEPS 72u
#define PIE_R 7
static const int8_t pie_sin[PIE_STEPS] = {
    0, 6, 11, 17, 22, 27, 32, 37, 41, 45, 49, 52,
    55, 58, 60, 62, 63, 64, 64, 64, 63, 62, 60, 58,
    55, 52, 49, 45, 41, 37, 32, 27, 22, 17, 11, 6,
    0, -6, -11, -17, -22, -27, -32, -37, -41, -45, -49, -52,
    -55, -58, -60, -62, -63, -64, -64, -64, -63, -62, -60, -58,
    -55, -52, -49, -45, -41, -37, -32, -27, -22, -17, -11, -6,
};
static const int8_t pie_cos[PIE_STEPS] = {
    64, 64, 63, 62, 60, 58, 55, 52, 49, 45, 41, 37,
    32, 27, 22, 17, 11, 6, 0, -6, -11, -17, -22, -27,
    -32, -37, -41, -45, -49, -52, -55, -58, -60, -62, -63, -64,
    -64, -64, -63, -62, -60, -58, -55, -52, -49, -45, -41, -37,
    -32, -27, -22, -17, -11, -6, 0, 6, 11, 17, 22, 27,
    32, 37, 41, 45, 49, 52, 55, 58, 60, 62, 63, 64,
};

/* Filled pie, wedge starting at 12 o'clock going clockwise.
 *   unavailable -> dotted ring (never looks like 0%)
 *   0%          -> solid outline, nothing inside
 *   1%..99%     -> >= 2 radial wedges, so 1% is visible
 *   100%        -> disc + outline, no seam */
static void draw_pie(Canvas* canvas, const UiCell* cell, uint32_t pct, bool avail) {
    const int32_t cx = cell->x + 8;
    const int32_t cy = cell->y + 9;

    if(!avail) {
        for(uint32_t i = 0; i < 360u / 15u; i++) {
            const uint32_t k = (i * 3u) % PIE_STEPS; /* 15 deg = 3 table steps */
            canvas_draw_dot(canvas, cx + (PIE_R * pie_sin[k]) / 64, cy - (PIE_R * pie_cos[k]) / 64);
        }
        return;
    }
    if(pct >= 100u) {
        canvas_draw_disc(canvas, cx, cy, PIE_R);
        canvas_draw_circle(canvas, cx, cy, PIE_R);
        return;
    }
    /* FLOOR, not ceil: at 99% the last wedge has to stay missing, otherwise 99% and
     * 100% would be pixel-identical and the boundary test would prove nothing.
     * 50% lands exactly on 36 steps, i.e. a true half. */
    if(pct == 0u) {
        /* Amendment 2: a valid 0% is an empty gauge - outline only, no spokes. The
         * "make it visible" floor below is for 1%, and it must not leak onto 0%,
         * otherwise 0% and unavailable would be indistinguishable. */
        canvas_draw_circle(canvas, cx, cy, PIE_R);
        return;
    }
    uint32_t steps = (pct * PIE_STEPS) / 100u;
    if(steps < 2u) {
        steps = 2u; /* a 1% reading must still leave a visible wedge */
    }
    for(uint32_t i = 0; i <= steps; i++) {
        const uint32_t k = i % PIE_STEPS;
        canvas_draw_line(canvas, cx, cy, cx + (PIE_R * pie_sin[k]) / 64, cy - (PIE_R * pie_cos[k]) / 64);
    }
    canvas_draw_circle(canvas, cx, cy, PIE_R);
}

/* Fit the used/total number into the width the cell has left, most precise form first.
 * Returns the rung for the evidence line, or NULL when even the shortest form does not fit.
 * The canvas font must already be the one the value is drawn in - measuring the number in a
 * different font is what made the old ladder under-count. */
static const char* fit_ratio(
    Canvas* canvas,
    char* val,
    size_t vsz,
    uint16_t used,
    uint16_t total,
    int32_t avail_w) {
    fmt_gib_ratio(val, vsz, used, total, false, 0);
    if((int32_t)canvas_string_width(canvas, val) <= avail_w) {
        return "dec";
    }
    fmt_gib_ratio(val, vsz, used, total, true, 0);
    if((int32_t)canvas_string_width(canvas, val) <= avail_w) {
        return "int";
    }
    return NULL;
}

/* One quadrant: label, measurement, visual. Nothing here may write outside the cell,
 * and the value goes through a fit ladder (measure, degrade, never clip), which is why
 * a clipped string is not reachable even if a label or a number is wider than expected.
 * What actually landed on screen is logged, so the capture test can tie a raster back
 * to the value that produced it instead of trusting this function. */
static void draw_metric(Canvas* canvas, const UiCell* cell, const Metric* m, uint8_t style) {
    const bool ratio = (style == StyleUsedTotal) && m->is_ratio;
    const bool circular = (style == StyleCircular);
    char label[20], val[16] = "";

    /* The gauge owns the lower band of the cell and never overlaps the text, so it is drawn
     * first and the text is laid out afterwards, with the number measured before it is drawn. */
    if(circular) {
        draw_pie(canvas, cell, m->pct, m->avail);
    } else {
        draw_bar(canvas, cell, m->pct, m->avail);
    }

    /* The unit moves into the label in used/total mode so the number keeps its width - but a
     * measurement is never traded for a unit. Measured on hardware, neither "12.4/32" nor
     * "12/32" fits a 59 px cell next to "RAM GB", and the old ladder ended there by drawing
     * "--": the screen claimed there was no RAM data while the app held a valid reading.
     * So the ladder is decimal+unit, integer+unit, then the plain label with the unit dropped. */
    if(ratio) {
        snprintf(label, sizeof(label), "%s GB", m->label);
    } else {
        snprintf(label, sizeof(label), "%s", m->label);
    }

    canvas_set_font(canvas, FontSecondary);
    const int32_t lw = (int32_t)canvas_string_width(canvas, label);
    const int32_t lw_plain =
        ratio ? (int32_t)canvas_string_width(canvas, m->label) : lw;
    const int32_t label_x = circular ? cell->x + 18 : cell->x;
    const int32_t right = cell->x + cell->w;
    const int32_t baseline = circular ? (cell->y + 17) : (cell->y + 11);
    int32_t avail_w = circular ? (int32_t)(cell->w - 20) : (int32_t)(cell->w - lw - 4);
    const char* rung = "full";
    const char* lbl = "plain"; /* which label form the ladder settled on */
    int32_t sign_w = 0;

    if(ratio) {
        lbl = "unit";
    }

    if(!m->avail) {
        snprintf(val, sizeof(val), "--");
        rung = "na";
    } else if(ratio) {
        canvas_set_font(canvas, FontPrimary);
        const char* fit =
            fit_ratio(canvas, val, sizeof(val), m->used_mib, m->total_mib, avail_w);
        bool unit_dropped = false;
        if(fit == NULL && lw_plain < lw) {
            snprintf(label, sizeof(label), "%s", m->label); /* keep the number, lose the unit */
            avail_w = (int32_t)(cell->w - lw_plain - 4);
            fit = fit_ratio(canvas, val, sizeof(val), m->used_mib, m->total_mib, avail_w);
            unit_dropped = true;
        }
        if(fit != NULL) {
            rung = unit_dropped ? "unit-dropped" : fit;
            if(unit_dropped) {
                lbl = "plain";
            }
        } else {
            snprintf(val, sizeof(val), "--");
            rung = "overflow";
        }
    } else {
        snprintf(val, sizeof(val), "%lu", (unsigned long)m->pct);
        canvas_set_font(canvas, FontPrimary);
        int32_t nw = (int32_t)canvas_string_width(canvas, val); /* the font it is drawn in */
        canvas_set_font(canvas, FontSecondary);
        int32_t sw = (int32_t)canvas_string_width(canvas, "%");
        if(nw + sw + 2 > avail_w) {
            sw = 0; /* drop the sign before anything gets clipped */
            rung = "nopct";
        }
        if(nw + sw + 2 > avail_w) {
            snprintf(val, sizeof(val), "--");
            nw = (int32_t)canvas_string_width(canvas, val);
            rung = "overflow";
        }
        sign_w = sw;
    }

    canvas_set_font(canvas, FontSecondary);
    canvas_draw_str(canvas, label_x, cell->y + 7, label);

    if(!m->avail) {
        canvas_set_font(canvas, FontPrimary);
        text_right(canvas, right, baseline, val);
    } else if(ratio) {
        canvas_set_font(canvas, FontPrimary);
        text_right(canvas, right, baseline, val);
    } else {
        if(sign_w != 0) {
            text_right(canvas, right, baseline, "%");
        }
        canvas_set_font(canvas, FontPrimary);
        text_right(canvas, right - sign_w - 2, baseline, val);
    }

    UI_TXT(
        "UITXT c=%s v=%s s=%u txt=%s lbl=%s rung=%s avail_w=%ld",
        m->label,
        circular ? "pie" : "bar",
        style,
        val,
        lbl,
        rung,
        (long)avail_w);
}

typedef struct {
    /* link + counters: worker-owned, NOT a view model (M5b) */
    bool usb_switched;
    uint8_t link; /* CdcCtrlLine bits */
    uint8_t view_id;
    uint32_t uptime_s;

    uint32_t rx_bytes, rx_frames, rx_dups, rx_telem, rx_static, rx_ping;
    uint32_t tx_frames, tx_telem, tx_static, tx_ping, tx_scan, tx_dropped, tx_stalls;
    uint32_t crc_errors, resyncs, len_rejects, ver_rejects;
    uint32_t seq_gaps, seq_loss;

    /* Last TELEM decoded from the host. The display gate is telem_data_tick (see
     * MonitorApp), NOT telem_valid: telem_valid is transport accounting (seq gap/dup
     * math) and stays set for placeholder frames, while the screen must never see them. */
    bool telem_valid;
    uint8_t last_seq;
    uint16_t cpu_x10, ram_used_mib, ram_total_mib;
    uint16_t gpu_gfx_x10, vram_used_mib, vram_total_mib;
    uint16_t tok_s_x10, strata_ws_mib;
    uint16_t strata_gpu_x10, strata_vram_mib, strata_rd_kibs, strata_wr_kibs;
    uint8_t strata_state;
    uint16_t src_flags;

    bool host_seen;
    char status[20];
} MonitorModel;
typedef struct {
    Gui* gui;
    ViewDispatcher* vd;
    View* view_dash; /* screen 1: PC hardware dashboard */
    View* view_strata; /* screen 2: Strata hierarchy */
    FuriThread* worker;
    FuriThreadId worker_id;

    FuriHalUsbInterface* prev_if;
    bool usb_switched;
    CdcCallbacks cdc_cb;
    volatile uint8_t view_active;

    uint8_t rx_ring[RX_RING_SIZE];
    uint32_t rx_head, rx_len;
    uint32_t partial_since_tick;
    uint8_t rx_scratch[IO_CHUNK];

    uint8_t tx_ring[TX_RING_SIZE];
    uint32_t tx_head, tx_len;
    uint8_t tx_scratch[CDC_DATA_SZ];
    volatile bool tx_inflight;
    uint32_t tx_inflight_since;

    volatile uint8_t link_now;
    volatile bool usb_evt;
    volatile bool hello_pending;
    volatile bool scan_request;
    volatile bool stop_requested;

    /* UI state. style is written by the GUI thread and snapshotted by the worker (one
     * byte, so no lock is needed); input_actions counts only consumed actions, i.e.
     * one per tap, and is what PING[2] reports. */
    uint8_t style;
    bool ui_want; /* push the model now instead of waiting for the next UI tick */
    bool ui_changed; /* content changed on the last UI pass: arms a canvas dump */
    /* Last NON-placeholder inbound TELEM. This, not telem_valid, is the freshness gate
     * for the screen: a placeholder must never become a measurement. */
    uint32_t telem_data_tick;
    UiState ui_last; /* memcmp target: push only when something visible changed */
    uint32_t ui_redraws, input_events, input_actions;
    uint8_t last_input_type;
    uint8_t ui_dump_req; /* canvas dump: diagnostic, serial log only */
    uint16_t ui_dumps; /* dumps issued this run (UI_DUMP_MAX caps this) */
    char scr_row[40]; /* hex line buffer on the heap, keeps the GUI stack small */
    /* Canvas dump, deliberately split in two halves: the draw callback (GUI thread) only
     * copies the 1024 B framebuffer into scr_snap, and the worker thread formats and logs
     * it. Measured evidence for why: the render path runs on the firmware's own `GuiSrv`
     * thread, whose stack a .fap cannot size, so 64 printf-style log calls must not sit
     * inside it. `pending` also gives the host a state it can wait on. */
    uint8_t scr_snap[SCR_W * SCR_H / 8u];
    uint8_t scr_snap_pending; /* 1 = snapshot taken, worker has not drained it yet */
    uint16_t scr_snap_id; /* dump id fixed at snapshot time; SCRM/SCRB/SCRE all carry it */
    uint8_t scr_snap_view;
    uint32_t scr_snap_wmark; /* free stack on the DRAWING thread at snapshot time */
    char scr_snap_thread[16]; /* ... and that thread's name */
    uint32_t last_uistat_tick;
    uint32_t last_capture_tick; /* canvas dump throttle (diagnostic only) */

    uint8_t tx_seq;
    uint32_t start_tick, last_telem_tick, last_ping_tick, last_static_tick, last_ui_tick;

    MonitorModel st;
} MonitorApp;

/* --------------------------------------------------------------------- ring -- */

static uint8_t ring_at(const MonitorApp* app, uint32_t idx) {
    return app->rx_ring[(app->rx_head + idx) % RX_RING_SIZE];
}

static uint8_t ring_crc8(const MonitorApp* app, uint32_t start, uint32_t len) {
    uint8_t crc = 0x00u;
    for(uint32_t i = 0; i < len; i++) {
        crc ^= ring_at(app, start + i);
        for(uint8_t bit = 0; bit < 8; bit++) {
            crc = (crc & 0x80u) ? (uint8_t)((crc << 1) ^ 0x07u) : (uint8_t)(crc << 1);
        }
    }
    return crc;
}

static void ring_push(MonitorApp* app, const uint8_t* buf, uint32_t len) {
    for(uint32_t i = 0; i < len; i++) {
        app->rx_ring[(app->rx_head + app->rx_len) % RX_RING_SIZE] = buf[i];
        app->rx_len++;
        if(app->rx_len == RX_RING_SIZE) {
            app->rx_head = (app->rx_head + 1) % RX_RING_SIZE;
            app->rx_len--;
            app->st.resyncs++;
        }
    }
}

/* Interface 1 only exists once usb_cdc_dual is REALLY live: touching if 1's stream
 * buffers while the profile is still cdc_single dereferences an uninitialised
 * stream and hard-faults the device. */
static bool cdc_ready(MonitorApp* app) {
    return app->usb_switched && (furi_hal_usb_get_config() == &usb_cdc_dual);
}

/* ----------------------------------------------------------------------- tx -- */

/* Hand the oldest queued packet to the USB stack. Worker thread only, and only when
 * nothing is in flight (G1-proven: back-to-back sends overwrite one endpoint buffer). */
static void monitor_tx_pump(MonitorApp* app) {
    if(app->tx_inflight || app->tx_len == 0u) {
        return;
    }
    if(!cdc_ready(app) || !(app->link_now & CdcCtrlLineDTR)) {
        return;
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
}

static void monitor_tx(MonitorApp* app, const uint8_t* buf, uint16_t len) {
    if(!cdc_ready(app) || !(app->link_now & CdcCtrlLineDTR)) {
        app->st.tx_dropped += len; /* nobody has the port open: count, never block */
        return;
    }
    for(uint16_t i = 0; i < len; i++) {
        if(app->tx_len >= TX_RING_SIZE) {
            app->st.tx_dropped++;
            continue;
        }
        app->tx_ring[(app->tx_head + app->tx_len) % TX_RING_SIZE] = buf[i];
        app->tx_len++;
    }
    app->st.tx_frames++;
    monitor_tx_pump(app);
}




/* ----------------------------------------------------------------- emitter -- */

static uint16_t be16(const uint8_t* p, uint32_t off) {
    return (uint16_t)((p[off] << 8) | p[off + 1u]);
}

static void emit_frame(MonitorApp* app, uint8_t type, const uint8_t* payload, uint16_t plen) {
    uint8_t frame[PROTO_OVERHEAD + PROTO_MAX_PAYLOAD];
    furi_assert(plen <= PROTO_MAX_PAYLOAD);
    frame[0] = PROTO_MAGIC_0;
    frame[1] = PROTO_MAGIC_1;
    frame[2] = PROTO_VERSION;
    frame[3] = type;
    frame[4] = (uint8_t)(plen >> 8);
    frame[5] = (uint8_t)(plen & 0xFFu);
    if(plen != 0u) {
        memcpy(frame + PROTO_HDR_LEN, payload, plen);
    }
    /* crc covers version+type+len+payload, i.e. bytes [2 .. 5+plen] */
    frame[PROTO_HDR_LEN + plen] = proto_crc8(&frame[2], (PROTO_HDR_LEN - 2u) + plen);
    monitor_tx(app, frame, (uint16_t)(PROTO_OVERHEAD + plen));
}

/* Placeholder telemetry: exact 36-byte layout, seq free-running, every metric field
 * zero and src_flags = SRC_FLAG_STRATA_DOWN so a host can never mistake these for
 * measurements. M2 replaces the zeros; nothing else in the frame changes. */
static void emit_telem(MonitorApp* app) {
    uint8_t p[TELEM_PAYLOAD_LEN];
    memset(p, 0, sizeof(p));
    p[PROTO_OFF_seq] = app->tx_seq++;
    p[PROTO_OFF_src_flags] = (uint8_t)(SRC_FLAG_STRATA_DOWN >> 8);
    p[PROTO_OFF_src_flags + 1u] = (uint8_t)(SRC_FLAG_STRATA_DOWN & 0xFFu);
    emit_frame(app, ProtoTypeTelem, p, TELEM_PAYLOAD_LEN);
    app->st.tx_telem++;
}

static void emit_static(MonitorApp* app) {
    uint8_t p[STATIC_PAYLOAD_LEN];
    memset(p, 0, sizeof(p)); /* field layout is finalised in M4, size is locked in M1 */
    emit_frame(app, ProtoTypeStatic, p, STATIC_PAYLOAD_LEN);
    app->st.tx_static++;
}

static void emit_ping(MonitorApp* app) {
    uint8_t p[4];
    p[0] = app->view_active;
    p[1] = (uint8_t)((app->link_now & CdcCtrlLineDTR) ? PING_FLAG_DTR : 0u);
    p[1] |= app->usb_switched ? PING_FLAG_DUAL : 0u;
    p[1] |= app->st.host_seen ? PING_FLAG_HOST : 0u;
    /* Read from ui_last, i.e. what the SCREEN actually holds, so "the dashboard is
     * showing -- for all four metrics" and "which style is on screen" are observable
     * without looking at the LCD. */
    const bool shown =
        app->ui_last.cpu_ok || app->ui_last.ram_ok || app->ui_last.gpu_ok || app->ui_last.vram_ok;
    if(!shown) {
        p[1] |= PING_FLAG_NO_DATA;
    }
    p[1] |= (uint8_t)((app->ui_last.style & 0x03u) << PING_STYLE_SHIFT);
    p[2] = (uint8_t)(app->input_actions & 0xFFu); /* one per consumed tap */
    p[3] = (uint8_t)(app->last_input_type + 1u);
    emit_frame(app, ProtoTypePing, p, 4u);
    app->st.tx_ping++;
}

static void emit_req_scan(MonitorApp* app) {
    emit_frame(app, ProtoTypeReqScan, NULL, 0u);
    app->st.tx_scan++;
}

/* ---------------------------------------------------------------- rx stream -- */

static void monitor_parse(MonitorApp* app) {
    uint32_t consumed = 0;

    while(consumed < app->rx_len) {
        uint32_t avail = app->rx_len - consumed;

        if(ring_at(app, consumed) != PROTO_MAGIC_0) {
            consumed++;
            app->st.resyncs++;
            continue;
        }
        if(avail < PROTO_HDR_LEN) break;
        if(ring_at(app, consumed + 1) != PROTO_MAGIC_1) {
            consumed++;
            app->st.resyncs++;
            continue;
        }

        uint8_t ver = ring_at(app, consumed + 2);
        uint8_t type = ring_at(app, consumed + 3);
        uint16_t plen = (uint16_t)((ring_at(app, consumed + 4) << 8) | ring_at(app, consumed + 5));

        if(plen > PROTO_MAX_PAYLOAD) {
            app->st.len_rejects++;
            consumed++;
            continue;
        }
        uint32_t flen = (uint32_t)PROTO_OVERHEAD + plen;
        if(avail < flen) break;

        if(ver != PROTO_VERSION) {
            app->st.ver_rejects++;
            consumed += flen;
            continue;
        }

        uint8_t want = ring_crc8(app, consumed + 2, (PROTO_HDR_LEN - 2u) + plen);
        uint8_t got = ring_at(app, consumed + flen - 1u);
        if(want != got) {
            app->st.crc_errors++;
            consumed += flen;
            continue;
        }

        uint32_t payload_off = consumed + PROTO_HDR_LEN;
        app->st.rx_frames++;
        app->st.host_seen = true;

        if(type == ProtoTypeTelem && plen >= TELEM_PAYLOAD_LEN) {
            uint8_t p[TELEM_PAYLOAD_LEN];
            for(uint32_t i = 0; i < TELEM_PAYLOAD_LEN; i++) {
                p[i] = ring_at(app, payload_off + i);
            }
            uint8_t seq = p[PROTO_OFF_seq];
            if(app->st.telem_valid) {
                uint8_t delta = (uint8_t)(seq - app->st.last_seq);
                if(delta == 0u) {
                    app->st.rx_dups++;
                } else if(delta > 1u) {
                    app->st.seq_gaps++;
                    app->st.seq_loss += (delta - 1u);
                }
            }
            app->st.last_seq = seq;
            app->st.telem_valid = true;
            app->st.cpu_x10 = be16(p, PROTO_OFF_cpu_x10);
            app->st.ram_used_mib = be16(p, PROTO_OFF_ram_used_mib);
            app->st.ram_total_mib = be16(p, PROTO_OFF_ram_total_mib);
            app->st.gpu_gfx_x10 = be16(p, PROTO_OFF_gpu_gfx_x10);
            app->st.vram_used_mib = be16(p, PROTO_OFF_vram_used_mib);
            app->st.vram_total_mib = be16(p, PROTO_OFF_vram_total_mib);
            app->st.strata_state = p[PROTO_OFF_strata_state];
            app->st.tok_s_x10 = be16(p, PROTO_OFF_tok_s_x10);
            app->st.strata_ws_mib = be16(p, PROTO_OFF_strata_ram_ws_mib);
            app->st.strata_gpu_x10 = be16(p, PROTO_OFF_strata_gpu_x10);
            app->st.strata_vram_mib = be16(p, PROTO_OFF_strata_vram_mib);
            app->st.strata_rd_kibs = be16(p, PROTO_OFF_strata_rd_kibs);
            app->st.strata_wr_kibs = be16(p, PROTO_OFF_strata_wr_kibs);
            app->st.src_flags = be16(p, PROTO_OFF_src_flags);
            app->st.rx_telem++;

            /* Placeholder signature: every metric byte zero AND src_flags exactly
             * SRC_FLAG_STRATA_DOWN, i.e. the frame this app itself emits. It keeps
             * feeding the transport accounting above, but it must never refresh the
             * data tick, so it can never be displayed as a measurement (M5b safety). */
            bool placeholder = (app->st.src_flags == SRC_FLAG_STRATA_DOWN);
            for(uint32_t i = 1; placeholder && i < PROTO_OFF_src_flags; i++) {
                if(p[i] != 0u) {
                    placeholder = false;
                }
            }
            if(!placeholder) {
                app->telem_data_tick = furi_get_tick();
            }
        } else if(type == ProtoTypeStatic) {
            app->st.rx_static++;
        } else if(type == ProtoTypePing) {
            app->st.rx_ping++;
        } else if(type == ProtoTypeHello) {
            /* the host (re)opened the link: answer with the slow frame + a ping */
            app->hello_pending = true;
            app->st.telem_valid = false; /* a new link is not a seq gap */
        }
        consumed += flen;
    }

    /* A lone 0xF7 that never completes must not wedge the parser. */
    if(consumed < app->rx_len) {
        if(app->partial_since_tick == 0u) {
            app->partial_since_tick = furi_get_tick();
        } else if(furi_get_tick() - app->partial_since_tick > 2000u) {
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

/* ------------------------------------------------------------- callbacks ISR -- */
/* USB interrupt context: one volatile write and a thread flag, nothing else. */

static void monitor_cb_rx_ep(void* ctx) {
    MonitorApp* app = ctx;
    if(app->worker_id != NULL) {
        furi_thread_flags_set(app->worker_id, WorkerFlagRx);
    }
}

static void monitor_cb_tx_ep(void* ctx) {
    MonitorApp* app = ctx;
    app->tx_inflight = false; /* IN completion: the host took the packet */
    if(app->worker_id != NULL) {
        furi_thread_flags_set(app->worker_id, WorkerFlagTx);
    }
}

static void monitor_cb_state(void* ctx, CdcState state) {
    MonitorApp* app = ctx;
    if(state == CdcStateConnected) {
        app->st.telem_valid = false;
    }
    app->usb_evt = true;
    if(app->worker_id != NULL) {
        furi_thread_flags_set(app->worker_id, WorkerFlagUsb);
    }
}

static void monitor_cb_ctrl_line(void* ctx, CdcCtrlLine ctrl_lines) {
    MonitorApp* app = ctx;
    app->link_now = (uint8_t)ctrl_lines;
    app->usb_evt = true;
    if(app->worker_id != NULL) {
        furi_thread_flags_set(app->worker_id, WorkerFlagUsb);
    }
}

/* ------------------------------------------------------------------- ui state -- */

/* The single freshness gate for the screen: a NON-placeholder inbound TELEM, no older
 * than TELEM_STALE_MS. Nothing on screen may be drawn without it. */
static bool telem_is_fresh(const MonitorApp* app, uint32_t now) {
    return (app->telem_data_tick != 0u) && ((now - app->telem_data_tick) < TELEM_STALE_MS);
}

/* Build the display-only snapshot and push it ONLY if something a human can see
 * actually changed. The M5 build repainted both views every 400 ms unconditionally;
 * this is the "no continuous animation" rule, and the UISTAT line measures it. */
static void ui_push_if_changed(MonitorApp* app, uint32_t now) {
    const MonitorModel* m = &app->st;
    const bool fresh = telem_is_fresh(app, now);
    UiState u;
    memset(&u, 0, sizeof(u));

    u.style = app->style;

    /* System path (screen 1): never consults a Strata flag - M5b amendment 1. */
    const bool m2 = src_is_m2_frame(m->src_flags);
    u.cpu_ok = system_pct_avail(fresh, m2, m->src_flags, SRC_M2_CPU_PRESENT, m->cpu_x10);
    u.gpu_ok = system_pct_avail(fresh, m2, m->src_flags, SRC_M2_GPU_PRESENT, m->gpu_gfx_x10);
    u.ram_ok = system_ratio_avail(
        fresh, m2, m->src_flags, SRC_M2_RAM_PRESENT, m->ram_used_mib, m->ram_total_mib);
    u.vram_ok = system_ratio_avail(
        fresh, m2, m->src_flags, SRC_M2_VRAM_PRESENT, m->vram_used_mib, m->vram_total_mib);
    u.cpu_x10 = m->cpu_x10;
    u.gpu_x10 = m->gpu_gfx_x10;
    u.ram_used_mib = m->ram_used_mib;
    u.ram_total_mib = m->ram_total_mib;
    u.vram_used_mib = m->vram_used_mib;
    u.vram_total_mib = m->vram_total_mib;
    u.sys_ram_known = u.ram_ok;

    /* Strata path (screen 2): same freshness gate plus the Strata health flags. */
    u.strata_down = (m->src_flags & SRC_FLAG_STRATA_DOWN) != 0u;
    u.tok_ok = strata_metric_avail(fresh, m->src_flags);
    u.sram_ok = strata_metric_avail(fresh, m->src_flags);
    u.sgpu_ok = strata_metric_avail(fresh, m->src_flags) && (m->strata_gpu_x10 <= PCT_FULL_X10);
    u.svram_ok = strata_ratio_avail(fresh, m->src_flags, m->strata_vram_mib, m->vram_total_mib);
    u.strata_vram_total_ok = u.svram_ok;
    u.disk_ok = strata_metric_avail(fresh, m->src_flags);
    /* M4 owns the STATIC payload layout, so the model footprint has no offset to read
     * yet. Publishing a number for it would be a made-up measurement: stays "--". */
    u.model_ok = false;
    u.tok_s_x10 = m->tok_s_x10;
    u.strata_ws_mib = m->strata_ws_mib;
    u.strata_gpu_x10 = m->strata_gpu_x10;
    u.strata_vram_mib = m->strata_vram_mib;
    u.strata_rd_kibs = m->strata_rd_kibs;
    u.strata_wr_kibs = m->strata_wr_kibs;

    u.link_live = app->usb_switched && ((app->link_now & CdcCtrlLineDTR) != 0u) && m->host_seen;
    if(app->st.status[0] != '\0') {
        snprintf(u.tag, sizeof(u.tag), "%s", "!usb");
    } else if(!fresh) {
        snprintf(u.tag, sizeof(u.tag), "%s", "no PC");
    } else {
        snprintf(u.tag, sizeof(u.tag), "%s", "live");
    }
    if(app->st.status[0] != '\0') {
        snprintf(u.tag2, sizeof(u.tag2), "%s", "!usb");
    } else if(!fresh) {
        snprintf(u.tag2, sizeof(u.tag2), "%s", "no PC");
    } else if(m->src_flags & SRC_FLAG_STRATA_NO_KEY) {
        snprintf(u.tag2, sizeof(u.tag2), "%s", "no key");
    } else if(u.strata_down) {
        snprintf(u.tag2, sizeof(u.tag2), "%s", "down");
    } else {
        snprintf(u.tag2, sizeof(u.tag2), "%s", "live");
    }

    /* Repaint only on a visible change. One exception: if a canvas capture is armed
     * (OK), the capture test needs an actual draw to read the framebuffer from, so an
     * armed capture forces exactly one repaint. That is why ui_redraws counts content
     * changes only - the UISTAT line is still an honest idle measurement. */
    const bool identical = (memcmp(&u, &app->ui_last, sizeof(u)) == 0);
    if(identical && (app->ui_dump_req == 0u)) {
        app->ui_changed = false;
        return; /* nothing visible changed: do not repaint */
    }
    if(identical == false) {
        /* Diagnostic: a content change during a window that is supposed to be idle is the
         * single most likely reason a UI gate becomes unreliable, so name the byte instead
         * of making a human diff 150 bytes of UiState by hand. */
        const uint8_t* a = (const uint8_t*)&u;
        const uint8_t* b = (const uint8_t*)&app->ui_last;
        uint32_t off = 0;
        while(off < sizeof(u) && a[off] == b[off]) {
            off++;
        }
        FURI_LOG_I(
            TAG,
            "UICHG off=%u old=%u new=%u redraws=%lu",
            (unsigned)off,
            (unsigned)(off < sizeof(u) ? b[off] : 0u),
            (unsigned)(off < sizeof(u) ? a[off] : 0u),
            (unsigned long)(app->ui_redraws + 1u));
    }
    app->ui_last = u;
    with_view_model(app->view_dash, UiState* model, { *model = u; }, true);
    with_view_model(app->view_strata, UiState* model, { *model = u; }, true);
    app->ui_changed = !identical;
    if(!identical) {
        app->ui_redraws++;
    }
}

/* ------------------------------------------------------------------- worker -- */

/* Defined below with the rest of the canvas diagnostic; the worker drains it each tick. */
static void ui_dump_emit(MonitorApp* app);
static void ui_thread_pool_probe(void);

static int32_t monitor_worker(void* ctx) {
    MonitorApp* app = ctx;
    app->worker_id = furi_thread_get_current_id();

    while(true) {
        /* 20 ms poll bounds TX latency (a 100 ms sleep made the 1 Hz cadence jitter);
         * a timeout must NOT skip the periodic block, or the 1 Hz TELEM/PING stop when
         * the host goes quiet - the exact bug that failed L4 on the probe. */
        uint32_t flags = furi_thread_flags_wait(
            WorkerFlagRx | WorkerFlagUsb | WorkerFlagTx | WorkerFlagStop, 0u, 20u);

        if(((flags & FuriFlagError) == 0u) && ((flags & WorkerFlagStop) != 0u)) {
            break;
        }
        if(app->stop_requested) {
            break;
        }

        if(cdc_ready(app)) {
            while(true) {
                int32_t n = furi_hal_cdc_receive(MONITOR_IF, app->rx_scratch, IO_CHUNK);
                if(n <= 0) break;
                app->st.rx_bytes += (uint32_t)n;
                ring_push(app, app->rx_scratch, (uint32_t)n);
                monitor_parse(app);
            }
            if(app->usb_evt) {
                app->usb_evt = false;
                app->link_now = furi_hal_cdc_get_ctrl_line_state(MONITOR_IF);
            }
        }

        uint32_t now = furi_get_tick();
        if(app->tx_inflight && ((now - app->tx_inflight_since) >= TX_STALL_MS)) {
            app->tx_inflight = false; /* host stopped draining: resume, don't latch off */
            app->st.tx_stalls++;
        }

        if(app->hello_pending) {
            app->hello_pending = false;
            emit_static(app);
            emit_ping(app);
            app->last_ping_tick = now;
        }
        if(app->scan_request) {
            app->scan_request = false;
            emit_req_scan(app);
        }
        /* DOWN used to re-send STATIC here; M5b gives DOWN/UP to the display style, so
         * the on-demand STATIC request is gone rather than being crammed onto another
         * key. STATIC still answers HELLO and still runs on its own 10 s period. */
        /* The 1 Hz producer runs off ticks, never off host traffic: a passive host must
         * still see one valid TELEM frame per second (M5 acceptance test). */
        if((now - app->last_telem_tick) >= TELEM_INTERVAL_MS) {
            app->last_telem_tick = now;
            emit_telem(app);
        }
        if((now - app->last_ping_tick) >= PING_INTERVAL_MS) {
            app->last_ping_tick = now;
            emit_ping(app);
        }
        if((now - app->last_static_tick) >= STATIC_INTERVAL_MS) {
            app->last_static_tick = now;
            emit_static(app);
        }
        monitor_tx_pump(app);

        /* ui_want makes a button press repaint inside one poll (~20 ms) instead of
         * waiting up to UI_REFRESH_MS; the periodic pass is what catches staleness. */
        if(app->ui_want || ((now - app->last_ui_tick) >= UI_REFRESH_MS)) {
            app->ui_want = false;
            app->last_ui_tick = now;
            app->st.link = app->link_now;
            app->st.usb_switched = app->usb_switched;
            app->st.view_id = app->view_active;
            app->st.uptime_s = (now - app->start_tick) / 1000u;
            ui_push_if_changed(app, now);
        }
        /* Canvas dump for tools/ui_capture.py, armed by the worker instead of by a
         * button: while `log` is streaming, the CLI session does not parse further
         * commands, so an in-band "input send" never reaches the app (measured on
         * hardware). The host therefore drives state purely through the protocol port
         * and taps, and the device captures every state change on its own. Throttled by
         * UI_CAPTURE_COOLDOWN_MS and capped by UI_DUMP_MAX so the log cannot flood. */
        if(app->ui_changed && app->ui_dump_req == 0u &&
           (now - app->last_capture_tick) >= UI_CAPTURE_COOLDOWN_MS &&
           app->ui_dumps < UI_DUMP_MAX) {
            app->ui_changed = false;
            app->last_capture_tick = now;
            app->ui_dump_req = 1;
            app->ui_want = true; /* guarantees exactly one draw to read the pixels from */
        }
        /* Drain the framebuffer the GUI thread copied (ui_snap_canvas). Formatting 64 hex
         * lines here instead of in the draw callback keeps the diagnostic off the GUI
         * thread's stack, which is the thread this app cannot size. */
        if(app->scr_snap_pending != 0u) {
            ui_dump_emit(app);
        }
        /* Diagnostic (serial log only): proof that redraws are change-driven. With no
         * telemetry on the wire this counter must stay flat, not tick 2-3 times/s. */
        if((now - app->last_uistat_tick) >= UISTAT_INTERVAL_MS) {
            app->last_uistat_tick = now;
            FURI_LOG_I(
                TAG,
                "UISTAT redraws=%lu fresh=%d style=%u dumps=%u/%u wmark=%lu",
                (unsigned long)app->ui_redraws,
                telem_is_fresh(app, now) ? 1 : 0,
                app->ui_last.style,
                app->ui_dumps,
                UI_DUMP_MAX,
                /* Worker thread stack high-water (measured by the worker itself): the
                 * 6 KiB bump is a decision this number makes, never a preemptive one. */
                (unsigned long)furi_thread_get_stack_space(furi_thread_get_current_id()));
            ui_thread_pool_probe();
        }
    }
    return 0;
}


/* -------------------------------------------------------------------- views -- */

/* Single-instance handle, used ONLY by the diagnostic canvas dump: a view draw
 * callback receives (canvas, model) and nothing else, but the dump has to run after the
 * last drawing operation. Set in main() before the dispatcher runs, cleared after it. */
static MonitorApp* g_app = NULL;

/* Diagnostic (M5b): "908 B free at the draw callback" only means something next to the
 * stack the thread was actually given. The render path was measured on the firmware's own
 * GuiSrv thread, whose stack a .fap cannot size (identical watermark at 4 KiB and 6 KiB app
 * stacks), so the configured size and each thread's own high-water mark are read from the
 * firmware thread list and logged. Runs on the .fap worker, never on the GUI thread. */
static void ui_thread_pool_probe(void) {
    static uint32_t ticks = 0;
    if((++ticks % 6u) != 1u) { /* one full table per ~60 s, not one per UISTAT */
        return;
    }
    FuriThreadList* list = furi_thread_list_alloc();
    if(list == NULL) {
        FURI_LOG_E(TAG, "UITHR status=alloc-failed");
        return;
    }
    if(!furi_thread_enumerate(list)) {
        furi_thread_list_free(list);
        FURI_LOG_E(TAG, "UITHR status=enumerate-failed");
        return;
    }
    for(size_t i = 0; i < furi_thread_list_size(list); i++) {
        const FuriThreadListItem* it = furi_thread_list_get_at(list, i);
        if(it == NULL || it->name == NULL) {
            continue; /* an unnamed row carries nothing a report can use */
        }
        char name[24];
        strlcpy(name, it->name, sizeof(name));
        for(char* p = name; *p != '\0'; p++) {
            if(*p == ' ') {
                *p = '_'; /* one key=value pair per line, no quoting needed */
            }
        }
        FURI_LOG_I(
            TAG,
            "UITHR thr=%s stack=%lu min_free=%lu state=%s",
            name,
            (unsigned long)it->stack_size,
            (unsigned long)it->stack_min_free,
            it->state != NULL ? it->state : "?");
    }
    FURI_LOG_I(TAG, "UITHR rows=%lu", (unsigned long)furi_thread_list_size(list));
    furi_thread_list_free(list);
}

/* Diagnostic (M5b): sample the drawing thread's stack watermark from the render path
 * itself. furi's watermark is a true high-water mark, so a shallow probe like this reads
 * the deepest stack the app thread has ever used - which is exactly the number the "raise
 * the stack only if measured free stack falls below 1200 B" rule needs. Kept separate
 * from the canvas dump so the dump's own logging frames cannot be mistaken for the
 * render path's cost. */
static void ui_stack_probe(void) {
    static uint32_t draws = 0;
    if((++draws & 0x0Fu) != 0u) {
        return;
    }
    /* The thread name is part of the measurement, not decoration: it is the only way to
     * tell whether the render path really runs on the .fap app thread (whose stack size we
     * control from application.fam) or on one of the firmware's own GUI threads (whose
     * stack we do not). Measured wmark came back identical at 908 B for both a 4 KiB and a
     * 6 KiB app stack, which is exactly the case this name field is meant to settle. */
    const FuriThreadId self = furi_thread_get_current_id();
    const char* name = furi_thread_get_name(self);
    FURI_LOG_I(
        TAG,
        "UISTACK draws=%lu wmark=%lu thread=%s",
        (unsigned long)draws,
        (unsigned long)furi_thread_get_stack_space(self),
        name != NULL ? name : "?");
}

#if UI_FB_CALIB
/* See UI_FB_CALIB: pixels chosen so that one dump answers every layout question at once -
 * which bit of a byte is which line, whether a byte spans 8 horizontal or 8 vertical px,
 * the page stride (0,8,16 rows) and the corner bytes. */
static const uint8_t ui_calib_xy[][2] = {
    {0, 0}, {1, 0}, {2, 0}, {4, 0}, {0, 1}, {0, 2}, {0, 4}, {0, 7},
    {8, 0}, {16, 0}, {0, 8}, {0, 16}, {8, 8}, {24, 17}, {63, 63}, {127, 63}, {127, 0},
};

static void ui_draw_calib(Canvas* canvas) {
    canvas_clear(canvas);
    canvas_set_color(canvas, ColorBlack);
    for(uint16_t i = 0; i < (sizeof(ui_calib_xy) / sizeof(ui_calib_xy[0])); i++) {
        /* No canvas_draw_pixel in SDK 1.5.1 (the compiler says so); a 1x1 line is the
         * same thing and is what the rest of this app already uses for single pixels. */
        canvas_draw_line(canvas, ui_calib_xy[i][0], ui_calib_xy[i][1],
                         ui_calib_xy[i][0], ui_calib_xy[i][1]);
    }
}
#endif

/* Diagnostic (M5b verification): capture the canvas framebuffer for tools/ui_capture.py.
 * CLI interface log only, never the protocol interface, never on screen: the wire keeps
 * carrying nothing but protocol frames, so this cannot disturb the G1/M5 transport evidence.
 *
 * Split into two halves on purpose:
 *   ui_snap_canvas() runs on the GUI thread inside the draw callback, where the buffer is
 *   valid. It does nothing but copy 1024 B and log one short SCRM line, because the render
 *   path was measured to run on the firmware's own GuiSrv thread, whose stack a .fap cannot
 *   size - so 64 printf-style log calls must not sit inside it.
 *   ui_dump_emit() runs on the .fap worker thread and formats the 64 SCRB lines and SCRE.
 *
 * The payload is RAW: `SCRB <dump> <chunk 0..63> <32 hex chars>` is the 16 framebuffer bytes
 * at byte offset chunk*16, byte for byte what u8g2 owns, with NO re-sorting and no assumed
 * bit/pixel layout. Turning those bytes into pixels is the host's job (tools/ui_capture.py
 * `fb_pixels`), because only the host can pin that mapping with a selftest: every attempt to
 * reinterpret it inside the firmware so far produced a sheared image and meaningless geometry
 * checks. */
static void ui_snap_canvas(Canvas* canvas, uint8_t view_id) {
    MonitorApp* app = g_app;

    if(app == NULL || app->ui_dump_req == 0u || app->ui_dumps >= UI_DUMP_MAX) {
        return;
    }
    app->ui_dump_req = 0;
    if(app->scr_snap_pending != 0u) {
        /* Worker is still draining the previous snapshot: skip this one rather than tear it.
         * The next content change captures the state anyway. */
        return;
    }

    const uint8_t* buf = canvas_get_buffer(canvas);
    const size_t bsz = canvas_get_buffer_size(canvas);
    const size_t want = SCR_W * SCR_H / 8u; /* 1024 B at 1 bpp */
    /* Strict equality on purpose: if the canvas ever hands back a different shape, refuse to
     * dump rather than print a picture that is not the screen. */
    if(bsz != want) {
        FURI_LOG_E(TAG, "SCRSKIP bsz=%u need=%u", (unsigned)bsz, (unsigned)want);
        return;
    }
    const uint16_t dump = app->ui_dumps++;
    /* The marker is deliberately name=value: positional % specifiers here kept tripping
     * -Werror=format-extra-args for no good reason, and a named marker is also easier to
     * read in a raw log. */
    const UiState* u = &app->ui_last;
    FURI_LOG_I(
        TAG,
        "SCRM %u view=%u style=%u cpu=%d,%u ram=%d,%u gpu=%d,%u vram=%d,%u "
        "tok=%d,%u disk=%d,%u down=%d link=%d",
        (unsigned)dump,
        (unsigned)view_id,
        (unsigned)u->style,
        (int)u->cpu_ok,
        (unsigned)u->cpu_x10,
        (int)u->ram_ok,
        (unsigned)u->ram_used_mib,
        (int)u->gpu_ok,
        (unsigned)u->gpu_x10,
        (int)u->vram_ok,
        (unsigned)u->vram_used_mib,
        (int)u->tok_ok,
        (unsigned)u->tok_s_x10,
        (int)u->disk_ok,
        (unsigned)u->strata_rd_kibs,
        (int)u->strata_down,
        (int)u->link_live);
    /* Copy, do not format: this is the GUI thread. The id is fixed here so SCRM, SCRB and
     * SCRE all refer to the same capture even though they are logged from two threads. */
    furi_check(bsz <= sizeof(app->scr_snap));
    memcpy(app->scr_snap, buf, bsz);
    app->scr_snap_id = dump;
    app->scr_snap_view = view_id;
    /* Watermark and thread name are sampled HERE, at the deepest point of the render path,
     * and reported later by SCRE: they describe the drawing thread, not the drainer. */
    const FuriThreadId self = furi_thread_get_current_id();
    const char* tname = furi_thread_get_name(self);
    app->scr_snap_wmark = furi_thread_get_stack_space(self);
    strlcpy(app->scr_snap_thread, tname != NULL ? tname : "?", sizeof(app->scr_snap_thread));
    app->scr_snap_pending = 1u;
}

/* Second half of the diagnostic, on the .fap worker thread: format and log what the GUI
 * thread copied. Nothing here touches the render path's stack. */
static void ui_dump_emit(MonitorApp* app) {
    static const char hexd[] = "0123456789abcdef";
    const uint32_t stride = SCR_W / 8u;
    const uint16_t dump = app->scr_snap_id;

    for(uint32_t chunk = 0; chunk < (SCR_W * SCR_H / 8u) / stride; chunk++) {
        char* p = app->scr_row;
        for(uint32_t b = 0; b < stride; b++) {
            const uint8_t v = app->scr_snap[chunk * stride + b];
            *p++ = hexd[v >> 4];
            *p++ = hexd[v & 0x0Fu];
        }
        *p = '\0';
        FURI_LOG_I(TAG, "SCRB %u %u %s", (unsigned)dump, (unsigned)chunk, app->scr_row);
    }
    /* `thread=` / `wmark=` are the DRAWING thread's, sampled inside the draw callback: the
     * stack policy for the render path is only meaningful if we know whose stack is being
     * measured, and the measurement has to be taken where the drawing actually happens. */
    FURI_LOG_I(
        TAG,
        "SCRE %u v%u redraws=%lu wmark=%lu thread=%s",
        dump,
        app->scr_snap_view,
        (unsigned long)app->ui_redraws,
        (unsigned long)app->scr_snap_wmark,
        app->scr_snap_thread);
    app->scr_snap_pending = 0u;
}

/* Screen 1: the PC hardware dashboard. Four quadrants, one measurement each, nothing
 * else. Every string here is either navigation or a measurement - there is no counter,
 * flag or transport text reachable, because none of them are in the view model. */
static void view_dash_draw(Canvas* canvas, void* model) {
    const UiState* u = model;
    char foot[40];

#if UI_FB_CALIB
    ui_draw_calib(canvas);
    ui_snap_canvas(canvas, VIEW_DASH);
    return;
#endif

    canvas_clear(canvas);
    canvas_set_color(canvas, ColorBlack);

    /* header + one-pixel dividers */
    canvas_set_font(canvas, FontPrimary);
    canvas_draw_str(canvas, HDR_TEXT_X, HDR_BASELINE, "PC MONITOR");
    if(u->tag[0] != '\0') {
        canvas_set_font(canvas, FontSecondary);
        text_right(canvas, HDR_RIGHT, HDR_BASELINE, u->tag);
    }
    canvas_draw_line(canvas, 0, HDR_DIVIDER_Y, (int32_t)SCR_W - 1, HDR_DIVIDER_Y);
    canvas_draw_line(canvas, 0, ROW_DIVIDER_Y, (int32_t)SCR_W - 1, ROW_DIVIDER_Y);
    canvas_draw_line(canvas, 0, FOOT_DIVIDER_Y, (int32_t)SCR_W - 1, FOOT_DIVIDER_Y);
    canvas_draw_line(
        canvas,
        COL_DIVIDER_X,
        CELL_Y_TOP,
        COL_DIVIDER_X,
        CELL_Y_BOT + CELL_H_BOT - 1);

    UI_TXT("UITXT c=header v=txt txt=PC-MONITOR tag=%s", u->tag[0] != '\0' ? u->tag : "-");

    /* footer: navigation only, with a fit ladder so it can never run off the edge */
    canvas_set_font(canvas, FontSecondary);
    snprintf(foot, sizeof(foot), "%s", "[L/R] Screen  [U/D] Style");
    if((int32_t)canvas_string_width(canvas, foot) > ((int32_t)SCR_W - 4)) {
        snprintf(foot, sizeof(foot), "%s", "[L/R]Scr  [U/D]Style");
    }
    canvas_draw_str(canvas, HDR_TEXT_X, FOOT_BASELINE, foot);
    UI_TXT("UITXT c=footer v=txt txt=%s", foot);

    const UiCell cells[4] = {
        {CELL_X_L, CELL_Y_TOP, CELL_W_L, CELL_H_TOP}, /* CPU */
        {CELL_X_R, CELL_Y_TOP, CELL_W_R, CELL_H_TOP}, /* RAM */
        {CELL_X_L, CELL_Y_BOT, CELL_W_L, CELL_H_BOT}, /* GPU */
        {CELL_X_R, CELL_Y_BOT, CELL_W_R, CELL_H_BOT}, /* VRAM */
    };

    const Metric metrics[4] = {
        {.label = "CPU",
         .avail = u->cpu_ok,
         .is_ratio = false,
         .pct = pct_from_x10(u->cpu_x10)},
        {.label = "RAM",
         .avail = u->ram_ok,
         .is_ratio = true,
         .pct = pct_of_ratio(u->ram_used_mib, u->ram_total_mib),
         .used_mib = u->ram_used_mib,
         .total_mib = u->ram_total_mib},
        {.label = "GPU",
         .avail = u->gpu_ok,
         .is_ratio = false,
         .pct = pct_from_x10(u->gpu_x10)},
        {.label = "VRAM",
         .avail = u->vram_ok,
         .is_ratio = true,
         .pct = pct_of_ratio(u->vram_used_mib, u->vram_total_mib),
         .used_mib = u->vram_used_mib,
         .total_mib = u->vram_total_mib},
    };

    for(uint8_t i = 0; i < 4u; i++) {
        draw_metric(canvas, &cells[i], &metrics[i], u->style);
    }

    ui_stack_probe(); /* before the snapshot: the render path's own stack high-water */
    ui_snap_canvas(canvas, VIEW_DASH);
}

/* One Strata grid cell: label left, value right, both FontSecondary, uppercase only so
 * the 8 px row pitch can never be broken by a descender. If a label and its value would
 * touch, the label loses its unit token first - values always stay intact. */
static void draw_grid_row(
    Canvas* canvas,
    int32_t x,
    int32_t right,
    int32_t baseline,
    const char* label,
    const char* value) {
    char short_label[12];
    canvas_set_font(canvas, FontSecondary);

    const int32_t cw = right - x;
    int32_t lw = (int32_t)canvas_string_width(canvas, label);
    const int32_t vw = (int32_t)canvas_string_width(canvas, value);
    const char* rung = "full";

    if(lw + vw + 4 > cw) {
        const char* sp = strchr(label, ' ');
        if(sp != NULL) {
            snprintf(short_label, sizeof(short_label), "%.*s", (int)(sp - label), label);
            label = short_label;
            lw = (int32_t)canvas_string_width(canvas, label);
            rung = "short";
        }
    }

    canvas_draw_str(canvas, x, baseline, label);
    text_right(canvas, right, baseline, value);
    UI_TXT(
        "UITXT c=%s v=grid txt=%s rung=%s cw=%ld lw=%ld vw=%ld",
        label,
        value,
        rung,
        (long)cw,
        (long)lw,
        (long)vw);
}

/* Screen 2: the Strata hierarchy. Generation speed is the hero; the rest is a
 * label-left / value-right grid. Deliberately no gauges here: with six secondary
 * metrics in 128x64 there is no room for a legible one, and a 7 px pie would be
 * decoration rather than data (documented in docs/m5b-ui-redesign.md). The global
 * style still selects the representation: percent versus used/total. */
static void view_strata_draw(Canvas* canvas, void* model) {
    const UiState* u = model;
    char foot[40], v[16];

#if UI_FB_CALIB
    ui_draw_calib(canvas);
    ui_snap_canvas(canvas, VIEW_STRATA);
    return;
#endif

    canvas_clear(canvas);
    canvas_set_color(canvas, ColorBlack);

    /* header: name + Strata health tag (state comes from src_flags, never from a zero) */
    canvas_set_font(canvas, FontPrimary);
    canvas_draw_str(canvas, HDR_TEXT_X, HDR_BASELINE, "STRATA");
    if(u->tag2[0] != '\0') {
        canvas_set_font(canvas, FontSecondary);
        text_right(canvas, HDR_RIGHT, HDR_BASELINE, u->tag2);
    }
    canvas_draw_line(canvas, 0, HDR_DIVIDER_Y, (int32_t)SCR_W - 1, HDR_DIVIDER_Y);
    canvas_draw_line(canvas, 0, STR_HERO_DIVIDER_Y, (int32_t)SCR_W - 1, STR_HERO_DIVIDER_Y);
    canvas_draw_line(canvas, 0, FOOT_DIVIDER_Y, (int32_t)SCR_W - 1, FOOT_DIVIDER_Y);
    canvas_draw_line(canvas, COL_DIVIDER_X, STR_GRID_TOP, COL_DIVIDER_X, STR_ROW_BASE_3);
    UI_TXT("UITXT c=header v=txt txt=STRATA tag=%s", u->tag2[0] != '\0' ? u->tag2 : "-");

    /* hero row: generation speed - the number that says whether Strata is producing */
    canvas_set_font(canvas, FontSecondary);
    canvas_draw_str(canvas, HDR_TEXT_X, STR_HERO_LABEL_Y, "GEN SPEED tok/s");
    if(u->tok_ok) {
        snprintf(
            v,
            sizeof(v),
            "%lu.%lu",
            (unsigned long)(u->tok_s_x10 / 10u),
            (unsigned long)(u->tok_s_x10 % 10u));
    } else {
        snprintf(v, sizeof(v), "%s", "--");
    }
    UI_TXT("UITXT c=GEN v=hero txt=%s", v);
    canvas_set_font(canvas, FontPrimary);
    text_right(canvas, HDR_RIGHT, STR_HERO_BASE, v);

    /* grid row 1: Strata GPU utilisation, VRAM */
    if(u->sgpu_ok) {
        snprintf(v, sizeof(v), "%lu%%", (unsigned long)pct_from_x10(u->strata_gpu_x10));
    } else {
        snprintf(v, sizeof(v), "%s", "--");
    }
    draw_grid_row(canvas, CELL_X_L, CELL_X_L + CELL_W_L, STR_ROW_BASE_1, "GPU", v);

    if(u->svram_ok) {
        if(u->style == StyleUsedTotal) {
            fmt_gib_ratio(v, sizeof(v), u->strata_vram_mib, u->vram_total_mib, false, 'G');
        } else {
            snprintf(v, sizeof(v), "%lu%%", (unsigned long)pct_of_ratio(u->strata_vram_mib, u->vram_total_mib));
        }
    } else {
        snprintf(v, sizeof(v), "%s", "--");
    }
    draw_grid_row(canvas, CELL_X_R, CELL_X_R + CELL_W_R, STR_ROW_BASE_1, "VRAM", v);

    /* grid row 2: Strata working set (percent of system RAM when that total is known),
     * model footprint (no STATIC layout until M4: it stays "--", never a guess) */
    const bool ram_pct = u->sram_ok && u->sys_ram_known && (u->style != StyleUsedTotal);
    if(!u->sram_ok) {
        snprintf(v, sizeof(v), "%s", "--");
    } else if(ram_pct) {
        snprintf(v, sizeof(v), "%lu%%", (unsigned long)pct_of_ratio(u->strata_ws_mib, u->ram_total_mib));
    } else {
        fmt_gib_num_u(v, sizeof(v), u->strata_ws_mib, 'G');
    }
    draw_grid_row(canvas, CELL_X_L, CELL_X_L + CELL_W_L, STR_ROW_BASE_2, "RAM", v);
    draw_grid_row(canvas, CELL_X_R, CELL_X_R + CELL_W_R, STR_ROW_BASE_2, "MODEL", "--");

    /* grid row 3: disk read / write */
    if(u->disk_ok) {
        fmt_kib(v, sizeof(v), u->strata_rd_kibs);
    } else {
        snprintf(v, sizeof(v), "%s", "--");
    }
    draw_grid_row(canvas, CELL_X_L, CELL_X_L + CELL_W_L, STR_ROW_BASE_3, "RD MB/S", v);

    if(u->disk_ok) {
        fmt_kib(v, sizeof(v), u->strata_wr_kibs);
    } else {
        snprintf(v, sizeof(v), "%s", "--");
    }
    draw_grid_row(canvas, CELL_X_R, CELL_X_R + CELL_W_R, STR_ROW_BASE_3, "WR MB/S", v);

    /* footer: same navigation text as screen 1 - the style is global, so the
     * instruction is honest on both screens */
    canvas_set_font(canvas, FontSecondary);
    snprintf(foot, sizeof(foot), "%s", "[L/R] Screen  [U/D] Style");
    if((int32_t)canvas_string_width(canvas, foot) > ((int32_t)SCR_W - 4)) {
        snprintf(foot, sizeof(foot), "%s", "[L/R]Scr  [U/D]Style");
    }
    canvas_draw_str(canvas, HDR_TEXT_X, FOOT_BASELINE, foot);
    UI_TXT("UITXT c=footer v=txt txt=%s", foot);

    ui_stack_probe();
    ui_snap_canvas(canvas, VIEW_STRATA);
}

/* GUI thread. Only flips the current view and latches requests; every byte that
 * leaves the device is written by the worker through the TX pump. */
#define CUSTOM_EVENT_QUIT 0xFFFFu

static void monitor_goto_view(MonitorApp* app, uint8_t id) {
    app->view_active = id;
    app->st.view_id = id;
    view_dispatcher_switch_to_view(app->vd, id);
}

static bool monitor_input(InputEvent* event, void* ctx) {
    MonitorApp* app = ctx;

    /* Raw event counter: log only. The diagnostic PING carries input_actions (the
     * consumed count), which is what turns "exactly one action per tap" into a
     * measurement on the wire. */
    app->input_events++;
    app->last_input_type = (uint8_t)event->type;
    FURI_LOG_I(TAG, "input key=%d type=%d view=%u style=%u", event->key, event->type, app->view_active, app->style);

    /* One tap reaches us as a SEQUENCE, and the sequence differs by source:
     *   physical button : Press, Release, Short (Short is synthesised by the service)
     *   CLI `input send` : Press, Release (nothing is synthesised - proven on hardware)
     * Reacting to Press AND Release fires every button twice (LEFT/RIGHT toggled back
     * to where it started); reacting to Press only, or to Short only, leaves the app
     * deaf to injected events. Release is the single edge present in both sequences,
     * so it is the one we act on: exactly one action per tap, keyboard or CLI.
     * A held key adds Repeat events, which are ignored, and still ends in exactly one
     * Release - so even a long press produces a single action. */
    if(event->type != InputTypeRelease) {
        return false;
    }

    switch(event->key) {
    case InputKeyBack:
        /* On 1.5.1 the dispatcher runs a FuriEventLoop: stop() from inside a view
         * callback was not enough to release view_dispatcher_run() here, so the quit
         * also goes through the custom-event queue, which is processed by that loop. */
        view_dispatcher_stop(app->vd);
        view_dispatcher_send_custom_event(app->vd, CUSTOM_EVENT_QUIT);
        app->input_actions++;
        return true;
    case InputKeyLeft:
    case InputKeyRight:
        /* The style is global: switching screens must never reset it (view ids stay
         * 1 and 2, which is what PING[0] reports and the gate asserts). */
        monitor_goto_view(app, (app->view_active == VIEW_DASH) ? VIEW_STRATA : VIEW_DASH);
        app->input_actions++;
        return true;
    case InputKeyOk:
        /* Behaviour unchanged by M5b (gate C5 still proves REQ_SCAN on the wire). Canvas
         * captures are armed by the worker on content change, not by a key: see the
         * worker loop, because an in-band `input send` is not parsed while `log` runs. */
        app->scan_request = true;
        app->input_actions++;
        return true;
    case InputKeyUp: /* previous style, wraps 1 -> 3 (docs/m5b-ui-redesign.md §7, gate C8) */
        app->style = (uint8_t)(((app->style + StyleCount - 2u) % StyleCount) + 1u);
        app->ui_want = true;
        app->input_actions++;
        return true;
    case InputKeyDown: /* next style, wraps 3 -> 1 */
        app->style = (uint8_t)((app->style % StyleCount) + 1u);
        app->ui_want = true;
        app->input_actions++;
        return true;
    default:
        return false;
    }
}

/* Back that any view leaves unconsumed arrives here ("Input Short Back Event"), so
 * the app still exits cleanly even if a future view forgets to handle BACK. */
static bool monitor_navigation_event(void* ctx) {
    MonitorApp* app = ctx;
    FURI_LOG_I(TAG, "navigation event -> quit");
    view_dispatcher_stop(app->vd);
    return true;
}

static bool monitor_custom_event(void* ctx, uint32_t event) {
    MonitorApp* app = ctx;
    if(event == CUSTOM_EVENT_QUIT) {
        FURI_LOG_I(TAG, "custom quit event");
        view_dispatcher_stop(app->vd);
        return true;
    }
    return false;
}


/* --------------------------------------------------------------------- usb -- */

static void monitor_usb_switch(MonitorApp* app) {
    app->prev_if = furi_hal_usb_get_config();
    FURI_LOG_E(TAG, "prev_if=%p locked=%d", (void*)app->prev_if, furi_hal_usb_is_locked());

    if(!furi_hal_usb_set_config(&usb_cdc_dual, NULL)) {
        snprintf(app->st.status, sizeof(app->st.status), "USB LOCKED");
        FURI_LOG_E(TAG, "set_config refused: USB is locked");
        return;
    }

    /* The profile switch happens on the USB service thread; interface 1 is not live
     * until get_config() really reports usb_cdc_dual. */
    for(uint8_t i = 0; i < 30 && furi_hal_usb_get_config() != &usb_cdc_dual; i++) {
        furi_delay_ms(10);
    }
    if(furi_hal_usb_get_config() != &usb_cdc_dual) {
        snprintf(app->st.status, sizeof(app->st.status), "SWITCH FAILED");
        FURI_LOG_E(TAG, "profile never became usb_cdc_dual");
        return;
    }
    app->usb_switched = true;
    FURI_LOG_E(TAG, "dual CDC up on if %u", MONITOR_IF);
}

static void monitor_cb_attach(MonitorApp* app) {
    app->cdc_cb.tx_ep_callback = monitor_cb_tx_ep;
    app->cdc_cb.rx_ep_callback = monitor_cb_rx_ep;
    app->cdc_cb.state_callback = monitor_cb_state;
    app->cdc_cb.ctrl_line_callback = monitor_cb_ctrl_line;
    app->cdc_cb.config_callback = NULL;
    furi_hal_cdc_set_callbacks(MONITOR_IF, &app->cdc_cb, app);
    app->link_now = furi_hal_cdc_get_ctrl_line_state(MONITOR_IF);
    FURI_LOG_E(TAG, "callbacks on if %u, link=0x%02x", MONITOR_IF, app->link_now);
}

static void monitor_start_worker(MonitorApp* app) {
    app->worker = furi_thread_alloc();
    furi_thread_set_name(app->worker, "PcMonitorWorker");
    furi_thread_set_stack_size(app->worker, 4096);
    furi_thread_set_callback(app->worker, monitor_worker);
    /* Without set_context the callback runs with ctx == NULL and the first
     * dereference faults the device (this caused every reboot during M1). */
    furi_thread_set_context(app->worker, app);
    furi_thread_start(app->worker);
    for(uint8_t i = 0; i < 50 && app->worker_id == NULL; i++) {
        furi_delay_ms(2);
    }
}

/* Nothing may stay registered on interface 1 once main() returns: the .fap module is
 * unloaded, so any callback pointer handed to firmware would dangle and the next CDC
 * event would jump into freed memory (BusFault/MemManage crash screens). Firmware
 * NULL-checks the slot (furi_hal_usb_cdc.c: if(callbacks[if_num] != NULL)), so NULL is
 * the supported detach. */
static void monitor_usb_exit(MonitorApp* app) {
    if(!app->usb_switched) {
        return;
    }
    FuriHalUsbInterface* target = (app->prev_if != NULL) ? app->prev_if : &usb_cdc_single;

    app->tx_inflight = false;
    app->tx_len = 0;
    furi_hal_cdc_set_callbacks(MONITOR_IF, NULL, NULL);
    furi_hal_usb_set_config(target, NULL);

    for(uint8_t i = 0; i < 100 && furi_hal_usb_get_config() != target; i++) {
        furi_delay_ms(10);
    }
    furi_delay_ms(200);
    app->usb_switched = false;
    FURI_LOG_E(TAG, "profile restored, if=%p", (void*)furi_hal_usb_get_config());
}

/* -------------------------------------------------------------------- main -- */

int32_t pc_monitor_app(void* p) {
    UNUSED(p);

    /* calloc, not malloc: every worker_id / prev_if / ring index must start clean.
     * An uninitialised worker_id once made a CDC callback call
     * furi_thread_flags_set() on garbage and hard-faulted the device. */
    MonitorApp* app = calloc(1, sizeof(MonitorApp));

    app->gui = furi_record_open(RECORD_GUI);
    app->vd = view_dispatcher_alloc();
    app->view_dash = view_alloc();
    app->view_strata = view_alloc();

    /* The model is UiState, not MonitorModel: a draw callback physically cannot reach a
     * transport counter, so the dashboard cannot become a debug console again. */
    view_allocate_model(app->view_dash, ViewModelTypeLocking, sizeof(UiState));
    view_allocate_model(app->view_strata, ViewModelTypeLocking, sizeof(UiState));
    view_set_context(app->view_dash, app);
    view_set_context(app->view_strata, app);
    view_set_draw_callback(app->view_dash, view_dash_draw);
    view_set_input_callback(app->view_dash, monitor_input);
    view_set_draw_callback(app->view_strata, view_strata_draw);
    view_set_input_callback(app->view_strata, monitor_input);

    view_dispatcher_add_view(app->vd, VIEW_DASH, app->view_dash);
    view_dispatcher_add_view(app->vd, VIEW_STRATA, app->view_strata);
    view_dispatcher_attach_to_gui(app->vd, app->gui, ViewDispatcherTypeFullscreen);
    view_dispatcher_set_event_callback_context(app->vd, app);
    view_dispatcher_set_navigation_event_callback(app->vd, monitor_navigation_event);
    view_dispatcher_set_custom_event_callback(app->vd, monitor_custom_event);

    app->view_active = VIEW_DASH;
    app->start_tick = furi_get_tick();
    app->last_telem_tick = app->start_tick;
    app->last_ping_tick = app->start_tick;
    app->last_static_tick = app->start_tick;
    app->last_uistat_tick = app->start_tick;
    app->style = StylePercent;

    /* Seed both views before the first switch, so the very first frame is already the
     * style-1 dashboard showing "--", never a zero-initialised UiState (style 0 would
     * render a bar with an empty value). The dump handle is only valid while the app
     * is running, which is exactly this window. */
    g_app = app;
    ui_push_if_changed(app, app->start_tick);
    app->ui_dump_req = 1; /* capture #0: the app as it looks with no telemetry at all */

    monitor_start_worker(app);
    monitor_usb_switch(app);
    if(app->usb_switched) {
        monitor_cb_attach(app);
    }

    /* Without this the dispatcher has no current view and run() returns at once, so
     * the app would exit the instant it started (and tear USB down behind itself). */
    view_dispatcher_switch_to_view(app->vd, VIEW_DASH);
    view_dispatcher_run(app->vd);

    app->stop_requested = true;
    if(app->worker_id != NULL) {
        furi_thread_flags_set(app->worker_id, WorkerFlagStop);
    }
    if(app->worker != NULL) {
        furi_thread_join(app->worker);
        app->worker_id = NULL;
        furi_thread_free(app->worker);
        app->worker = NULL;
    }

    monitor_usb_exit(app);

    g_app = NULL; /* the diagnostic canvas-dump handle must not outlive the app */
    view_dispatcher_remove_view(app->vd, VIEW_DASH);
    view_dispatcher_remove_view(app->vd, VIEW_STRATA);
    view_free(app->view_dash);
    view_free(app->view_strata);
    view_dispatcher_free(app->vd);
    furi_record_close(RECORD_GUI);

    free(app);
    return 0;
}
