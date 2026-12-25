# Vendor firmware

Some devices run firmware their vendor writes, which the driver loads at start-up: Intel's Wi-Fi
adapters, the display microcontroller (DMC) on Intel graphics, and every processor inside AMD's
graphics. None of it is open source, and
none of it is in this repository or in the EggOS image (D265). eggspot mirrors the files whose
licence allows redistribution in its own component store, as optional components the user installs
on request:

```
component install wifi-firmware
component install display-firmware
component install amd-gpu-firmware
```

The store is the default source. When it cannot be reached, or does not offer the component,
`component install` downloads the same files from linux-firmware's tagged release instead. Either
way every file is checked against the SHA-256 pinned in `userland/components/src/firmware.rs`, so
both sources give the same bytes.

## Where the files come from

All files come from linux-firmware's release `20261019`
(`https://gitlab.com/kernel-firmware/linux-firmware/-/raw/20261019/<path>`), pinned by SHA-256.
`cargo xtask` fetches them into `target/firmware/20261019/` when it builds the component store.

Each component installs its folder under `/usr/lib/firmware/`, which the base links into the
component. The folder also holds the licence text and a `WHENCE` file: the entries for these files
from linux-firmware's `WHENCE` (the driver's header, each file's entry, the licence lines).

### `wifi-firmware`: Intel Wi-Fi (`/usr/lib/firmware/intel/iwlwifi/`)

| File | Adapter |
| --- | --- |
| `iwlwifi-cc-a0-77.ucode` | Wi-Fi 6 AX200 |
| `iwlwifi-QuZ-a0-hr-b0-77.ucode`, `iwlwifi-Qu-b0-hr-b0-77.ucode`, `iwlwifi-Qu-c0-hr-b0-77.ucode` | Wi-Fi 6 AX201 (by the chipset's revision) |
| `iwlwifi-ty-a0-gf-a0-77.ucode`, `iwlwifi-ty-a0-gf-a0.pnvm` | Wi-Fi 6E AX210 |
| `iwlwifi-so-a0-gf-a0-77.ucode`, `iwlwifi-so-a0-gf-a0.pnvm` | Wi-Fi 6E AX211 |

Every Wi-Fi firmware file is the API 77 build, the one OpenBSD's `iwx(4)` (the driver's reference,
D272) runs.

Licence: `LICENCE.iwlwifi_firmware` (Intel; redistribution in binary form allowed, with the
copyright notice and licence).

### `display-firmware`: Intel display (`/usr/lib/firmware/i915/`)

| File | Graphics |
| --- | --- |
| `tgl_dmc_ver2_12.bin` | Tiger Lake |
| `adls_dmc_ver2_01.bin` | Alder Lake S |
| `adlp_dmc.bin` | Alder Lake P |
| `mtl_dmc.bin` | Meteor Lake |

Licence: `LICENSE.i915` (Intel; redistribution in binary form allowed, with the copyright notice
and licence).

### `amd-gpu-firmware`: AMD graphics (`/usr/lib/firmware/amdgpu/`)

| Files | Graphics |
| --- | --- |
| `vega10_*`, `vega12_*`, `vega20_*` | Radeon RX Vega, Pro Vega 20, Radeon VII |
| `raven_*`, `picasso_*`, `raven2_*`, `renoir_*`, `green_sardine_*` | Ryzen processors with Vega graphics |
| `navi10_*`, `navi12_*`, `navi14_*` | Radeon RX 5000 |
| `sienna_cichlid_*`, `navy_flounder_*`, `dimgrey_cavefish_*`, `beige_goby_*` | Radeon RX 6000 |
| `vangogh_*`, `yellow_carp_*`, `gc_10_3_6_*`, `gc_10_3_7_*` | Processors with RDNA 2 graphics |
| `gc_11_0_0_*`, `gc_11_0_2_*`, `gc_11_0_3_*`, `psp_13_0_*`, `smu_13_0_*`, `sdma_6_0_*` | Radeon RX 7000 |
| `gc_11_0_1_*`, `gc_11_0_4_*`, `gc_11_5_*`, `psp_14_0_*_toc`, `sdma_6_1_*` | Processors with RDNA 3 graphics |
| `gc_12_0_*`, `psp_14_0_*_sos`, `smu_14_0_*`, `sdma_7_0_*` | Radeon RX 9000 |
| `*_dmcub` | The display microcontroller of all of them from Renoir on |

Of each GPU's files, `sos` or `toc` is for the security processor, `smc` or `smu` for the power
processor, `sdma` for the copy engine, `pfp`, `me`, `ce`, `mec` and `mes` for the command processors,
and `rlc` and `imu` for what starts the graphics engine. The driver loads only those of the GPU that
is there; `/proc/driver/display` names the ones it waits for.

Licence: `LICENSE.amdgpu` (AMD; redistribution in binary form allowed, with the copyright notice and
licence).

## Files the store does not carry

linux-firmware carries only files that may be redistributed, so every file EggOS pins today is in
the store. Firmware that may not be redistributed is never mirrored: a driver that needs such a
file downloads it from the vendor on the user's request only, and it is listed here with the
reason. None of the drivers EggOS has needs one yet. A known example a later driver would meet:

- Broadcom's `b43` Wi-Fi firmware: it exists only inside Broadcom's own drivers, from which
  `b43-fwcutter` extracts it, and Broadcom's licence does not allow passing it on.

## Updating the pins

To move to a newer linux-firmware release, change `LINUX_FIRMWARE_TAG` and each file's SHA-256
(and `WHENCE`'s) in `userland/components/src/firmware.rs`, after checking each file's licence in
the new `WHENCE`. A file whose bytes do not match its pin fails the store build and the fallback
install alike.
