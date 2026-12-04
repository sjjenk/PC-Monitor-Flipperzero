# FAP compatibility — the "Outdated App" rejection

## Symptom

Launching an installed app from the Flipper menu shows **"Outdated App"** and the app
never starts. Nothing to do with USB, the manifest, or where the file sits on the SD
card: it is the loader refusing the binary before it runs.

## Mechanism

Every `.fap` carries a binary `.fapmeta` ELF section written at link time by
`fbt/elfmanifest.py`:

```
<IIIh       magic 'HDGR' (0x52474448), manifest_version, api_version, hardware_target
<hI32s?32s  stack_size (SIGNED int16), app_version, name[32], has_icon, icon[32]
```

`api_version = (major << 16) | minor` and it is simply the **SDK version the app was
built against**. The loader compares it with the firmware's own API level and returns
`LoaderStatusErrorOutdatedApp` when the app is older. There is no "force" switch.

## Evidence from this project

Device firmware **1.5.1 = API 88.2**, target **f7 (7)**, ufbt 0.2.6 / SDK 1.5.1.

| Artifact | Embedded API | Target | Result |
|---|---|---|---|
| `/ext/apps/USB/pc_monitor_usb.fap` (third-party catalog app) | **87.1** | 7 | refused — "Outdated App" |
| `flipper/applications_user/cdc_probe/dist/cdc_probe.fap` | **88.2** | 7 | launches |
| `flipper/applications_user/pc_monitor/dist/pc_monitor.fap` | **88.2** | 7 | launches (M5) |
| `/ext/apps_manifests/findmy.fim` | 87.1 | — | will show the same error; unrelated to this project, needs its own rebuild |

The third-party app could not be rebuilt here because its source is not on this
machine, which is why the project now owns its own app (`pc_monitor`).

## The guard

`tools/fap_meta.py` decodes the stamp from a local build, from an installed file
pulled off the SD card, or both, and fails the build/deploy on mismatch:

```bash
# local artifact must match the device
python tools/fap_meta.py flipper/applications_user/pc_monitor/dist/pc_monitor.fap \
    --require-api 88.2 --require-target 7

# prove what is actually installed (pulls the file, decodes it, compares bytes)
python tools/fap_meta.py --device COM3 --fap-path /ext/apps/USB/pc_monitor.fap \
    --require-api 88.2 --require-target 7 --keep artifacts/installed_pc_monitor.fap
```

`--check-proto` (same tool) additionally validates every `applications_user/*/**/proto.h`
against `protocol/v1/protocol.json` — constants, TELEM field offsets, message types,
`src_flags` bits, the four `_Static_assert` literals — and asserts the header copies are
byte-identical, so the protocol cannot silently drift between the probe and the app.

## Checks worth running before blaming the app

* `APPCHK` at the end of `ufbt` output prints `Target: …, API: …` — that is the same
  number the loader will embed. If it is below the firmware's, the app will be refused.
* `storage md5 <path>` on the device vs `Get-FileHash -Algorithm MD5` locally proves the
  installed bytes are the ones you built.
* `stack_size` is packed as a **signed int16**, so an app stack of 32768 or more cannot be
  represented; `fap_meta.py` rejects it rather than shipping a corrupt manifest.

## Recovery path for the retired third-party app

Removed from the SD card after the replacement passed its hardware gate, but preserved:

* `artifacts/retired/pc_monitor_usb.fap` (6784 B, sha256 `b6164729ef40b2b9…`, API 87.1)
* `artifacts/retired/pc_monitor_usb.fim` (923 B)

Restore with:

```bash
python "$env:USERPROFILE\.ufbt\current\scripts\storage.py" -p COM3 send \
    artifacts/retired/pc_monitor_usb.fap /ext/apps/USB/pc_monitor_usb.fap
```

It will still be refused until it is rebuilt against API 88.2.
