#pragma once
/*
 * Shared wire-protocol definition for the Flipper<->PC monitor link, firmware v1.
 *
 * NOTE (M1): this file is a hand-written mirror of the Rust definition in
 * pcmon/src/proto.rs. From M4 onward it is REPLACED by the output of
 * `cargo run --bin gen_protocol` and the diff is checked by CI
 * (`cargo run --bin gen_protocol -- --check`). Kept layout-identical on purpose.
 *
 * Frame envelope (fixed, big-endian lengths, no struct casting on either side):
 *   [0] 0xF7 | [1] 0x50 | [2] version | [3] type | [4..5] payload_len_be16
 *   [6..] payload | [last] crc8
 *   frame_len = payload_len + 7
 *
 * crc8 = CRC-8 (poly 0x07, init 0x00, xorout 0x00, non-reflected) computed over
 * bytes [2 .. 5+payload_len]  i.e. version + type + len + payload.
 */

#include <stdint.h>
#include <stddef.h>

#define PROTO_MAGIC_0 0xF7u
#define PROTO_MAGIC_1 0x50u
#define PROTO_VERSION 0x01u
#define PROTO_HDR_LEN 6u
#define PROTO_CRC_LEN 1u
#define PROTO_OVERHEAD (PROTO_HDR_LEN + PROTO_CRC_LEN) /* == 7 */
#define PROTO_MAX_PAYLOAD 64u
#define PROTO_MAX_FRAME (PROTO_OVERHEAD + PROTO_MAX_PAYLOAD) /* == 71 */

/* Message types (single source of truth, mirrored in pcmon/src/proto.rs) */
typedef enum {
    ProtoTypeHello = 0x01, /* host -> Flipper, payload 0  : link opened */
    ProtoTypeStatic = 0x02, /* host -> Flipper, payload 44 : slow-changing info */
    ProtoTypeTelem = 0x03, /* host -> Flipper, payload 36 : 1 Hz telemetry */
    ProtoTypeReqScan = 0x04, /* Flipper -> host, payload 0  : force disk rescan */
    ProtoTypePing = 0x05, /* either direction, payload 4  : liveness */
} ProtoType;

/* TELEM payload field table: X(name, offset, size). Offsets are explicit so the
 * generated Rust table and this table can be compared field-by-field. */
#define TELEM_FIELD_LIST(X) \
    X(seq, 0, 1) \
    X(cpu_x10, 1, 2) \
    X(ram_used_mib, 3, 2) \
    X(ram_total_mib, 5, 2) \
    X(gpu_gfx_x10, 7, 2) \
    X(gpu_memact_x10, 9, 2) \
    X(gpu_temp_c16, 11, 2) \
    X(vram_used_mib, 13, 2) \
    X(vram_total_mib, 15, 2) \
    X(strata_state, 17, 1) \
    X(tok_s_x10, 18, 2) \
    X(strata_ram_ws_mib, 20, 2) \
    X(strata_ram_priv_mib, 22, 2) \
    X(strata_gpu_x10, 24, 2) \
    X(strata_vram_mib, 26, 2) \
    X(strata_disk_100mib, 28, 2) \
    X(strata_rd_kibs, 30, 2) \
    X(strata_wr_kibs, 32, 2) \
    X(src_flags, 34, 2)

/* Sum the declared field sizes. The accumulator MUST be a real named macro that
 * is still defined at expansion time (a throwaway `X` that gets #undef'd before
 * use silently expands to nothing but literal `X(...)` tokens). */
#define PROTO_SIZE_SUM(name, off, size) + (size)
#define TELEM_PAYLOAD_LEN (0 TELEM_FIELD_LIST(PROTO_SIZE_SUM))

/* STATIC payload: fixed 44 bytes (layout finalised in M4; size locked now). */
#define STATIC_PAYLOAD_LEN 44u

/* Compile-time size assertions (gate G3): must hold in C and in Rust. */
_Static_assert(TELEM_PAYLOAD_LEN == 36u, "TELEM payload must be 36 bytes");
_Static_assert(TELEM_PAYLOAD_LEN + PROTO_OVERHEAD == 43u, "TELEM frame must be 43 bytes");
_Static_assert(PROTO_OVERHEAD == 7u, "frame overhead must be 7 bytes");
_Static_assert(STATIC_PAYLOAD_LEN + PROTO_OVERHEAD == 51u, "STATIC frame must be 51 bytes");

/* TELEM source-flag bits (src_flags, big-endian u16 at offset 34) */
#define SRC_FLAG_GPU_PMLOG (1u << 0) /* gfx util from ADL2 PMLog ACTIVITY_GFX */
#define SRC_FLAG_GPU_MEMACT (1u << 1) /* ACTIVITY_MEM available (diagnostics only) */
#define SRC_FLAG_VRAM_ADL (1u << 2) /* VRAM from ADL2 */
#define SRC_FLAG_VRAM_DXGI (1u << 3) /* VRAM from DXGI (cross-check) */
#define SRC_FLAG_VRAM_PDH (1u << 4) /* VRAM from PDH adapter counter */
#define SRC_FLAG_MMAP_IO_MASKED (1u << 5) /* Strata disk I/O excludes mmap faults */
#define SRC_FLAG_STRATA_DOWN (1u << 6) /* Strata not installed / not running */
#define SRC_FLAG_STRATA_NO_KEY (1u << 7) /* /metrics rejected our bearer key */

/* seq is an 8-bit free-running counter, 255 -> 0. Gap math MUST be unsigned
 * modular: delta = (uint8_t)(now - last); delta == 0 -> duplicate,
 * delta == 1 -> in order, delta > 1 -> (delta - 1) frames lost.
 * Never use seq to decide staleness (that is time-based only). */

static inline uint8_t proto_crc8(const uint8_t* data, size_t len) {
    uint8_t crc = 0x00u;
    for(size_t i = 0; i < len; i++) {
        crc ^= data[i];
        for(uint8_t bit = 0; bit < 8; bit++) {
            crc = (crc & 0x80u) ? (uint8_t)((crc << 1) ^ 0x07u) : (uint8_t)(crc << 1);
        }
    }
    return crc;
}
