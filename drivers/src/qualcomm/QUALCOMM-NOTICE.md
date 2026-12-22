# Notices for Qualcomm's coprocessor plumbing (`drivers/src/qualcomm/`)

Everything in this folder was written by EggOS from what Linux's drivers show about the
hardware and the firmware's protocols, read as facts; no code, tables or comments were
copied. Linux is published under the GPL version 2, which does not reach facts about hardware
and protocols, so no licence text is reproduced here. The sources, all in the Linux kernel:

- `scm.rs` (#230): the SMC calling convention of Qualcomm's secure channel manager, its
  argument word, the interrupted, wait-queue and busy answers, and the PAS commands, from
  `drivers/firmware/qcom/qcom_scm.c`, `qcom_scm-smc.c` and `qcom_scm.h`.
- `mdt.rs` (#230): the split firmware image (the hash segment's flag, the relocatable flag,
  the metadata TrustZone checks and the `.bNN` segment files), from
  `drivers/soc/qcom/mdt_loader.c`.
- `rpmh.rs` (#230): the command database's layout, from `drivers/soc/qcom/cmd-db.c`; the RSC's
  DRV and TCS registers for versions 2 and 3 and an active-only write, from
  `drivers/soc/qcom/rpmh-rsc.c` and `rpmh-internal.h`; the corner vote a remote processor
  needs, from `drivers/pmdomain/qcom/rpmhpd.c`.
- `smem.rs` (#230): the partition table, partition and item headers and how items are
  allocated, from `drivers/soc/qcom/smem.c`; the TCSR hardware mutexes, from
  `drivers/hwspinlock/qcom_hwspinlock.c`.
- `glink.rs` (#230): the SMEM rings and their descriptor, from
  `drivers/rpmsg/qcom_glink_smem.c`; GLINK's commands, version negotiation, channel opening
  and intents, from `drivers/rpmsg/qcom_glink_native.c` and `qcom_glink_native.h`; the
  doorbells, from `drivers/mailbox/qcom-apcs-ipc-mailbox.c` and `qcom-ipcc.c`.
- `pmic_glink.rs` (#230): the services' channel and message header, from
  `drivers/soc/qcom/pmic_glink.c` and `include/linux/soc/qcom/pmic_glink.h`; the USB-C port
  notifications and their acknowledgment, from `drivers/soc/qcom/pmic_glink_altmode.c`; the
  battery manager's status, information and notifications, from
  `drivers/power/supply/qcom_battmgr.c`.
- `mod.rs` and the kernel's `qualcomm_adsp` (#230): the ADSPs' PAS peripherals, their device
  tree images and the power rails they need, from `drivers/remoteproc/qcom_q6v5_pas.c`.
- `spmi.rs` (#232): the PMIC arbiter's versions 5 and 7, the PPID-to-channel table and its owners, the observer and channel registers and the command word, from `drivers/spmi/spmi-pmic-arb.c`.
- `wled.rs` (#232): WLED4's and WLED5's control and sink registers, string enables, brightness and sync, from `drivers/video/backlight/qcom-wled.c`.
- `rpmh.rs`'s regulators (#232): the resource names and the VRM voltage and enable registers, from `drivers/regulator/qcom-rpmh-regulator.c`.
- `smem.rs`'s global heap (#234): the header's table of contents and its entries, from `drivers/soc/qcom/smem.c`.
- `smd.rs` (#234): the channel allocation tables, the info and FIFO items, the byte and word info layouts, the packet header and the open handshake, from `drivers/rpmsg/qcom_smd.c`.
- `smd_rpm.rs` (#234): the request and answer formats, from `drivers/soc/qcom/smd-rpm.c` and `include/linux/soc/qcom/smd-rpm.h`; the regulators' resource types and keys, from `drivers/regulator/qcom_smd-regulator.c`.
- `spmi.rs`'s versions 1 to 3 (#234) and `wled.rs`'s WLED3 (#234), from `drivers/spmi/spmi-pmic-arb.c` and `drivers/video/backlight/qcom-wled.c`.
- `smp2p.rs` (#235): the item's header and entries and how an entry is added, from `drivers/soc/qcom/smp2p.c`; the Q6 processors' fatal, ready, handover, stop-acknowledged and stop bits, from `drivers/remoteproc/qcom_q6v5.c` and the device trees' `qcom,smem-states`.
- `ucsi_glink.rs` (#235): the read-buffer, write-buffer and notification messages, from `drivers/usb/typec/ucsi/ucsi_glink.c`; the UCSI data structure, commands, CCI bits and connector status fields, from `drivers/usb/typec/ucsi/ucsi.h` and `ucsi.c`.
- `smd.rs`'s edges and `smem.rs`'s `shared_item` (#238): where a remote's channels are looked for, from `drivers/rpmsg/qcom_smd.c` and `drivers/soc/qcom/smem.c`; `smd_rpm.rs`'s core rail and corner key, from `drivers/pmdomain/qcom/rpmpd.c`; the MSM8996's ADSP, from `drivers/remoteproc/qcom_q6v5_pas.c` and `arch/arm64/boot/dts/qcom/msm8996.dtsi`.
- `glink.rs`'s IPCC receive side and `smem.rs`'s mutex bust (#235), from `drivers/mailbox/qcom-ipcc.c` and `drivers/hwspinlock/qcom_hwspinlock.c`; the kernel's ADSP restart (stop, PAS shutdown, crash reason item 423), from `drivers/remoteproc/qcom_q6v5.c`, `qcom_q6v5_pas.c` and `drivers/soc/qcom/smem.c`.
- `gcc.rs` and `gcc_tables.rs` (#239): the clocks, power domains and resets of the USB ports and how each is switched, from `drivers/clk/qcom/gcc-x1e80100.c`, `gcc-sc8280xp.c`, `gcc-msm8996.c`, `tcsrcc-x1e80100.c`, `clk-branch.c`, `clk-rcg2.c` and `gdsc.c`, with the indexes of `include/dt-bindings/clock/`.
- `usb2_phy.rs` (#239): the three high-speed PHYs' registers and start sequences, from `drivers/phy/qualcomm/phy-qcom-snps-eusb2.c`, `phy-qcom-snps-femto-v2.c` and `phy-qcom-qusb2.c`; the repeater's, from `phy-qcom-eusb2-repeater.c`.
- `usb3_phy.rs` and `usb3_phy_tables.rs` (#239): the SuperSpeed PHYs' blocks, start sequence and settings, from `drivers/phy/qualcomm/phy-qcom-qmp-usb.c`, `phy-qcom-qmp-combo.c` and the register headers beside them.
- `usb_port.rs` (#239): what the device trees say, from `Documentation/devicetree/bindings/usb/qcom,dwc3.yaml` and `snps,dwc3.yaml`.

How a restart is acknowledged over SMP2P (`smp2p.rs`) was learned from Linux's
`drivers/soc/qcom/smp2p.c`, and that a crashed processor is shut down without being asked to stop
from `drivers/remoteproc/qcom_q6v5.c` (GPL-2.0), read as facts about the protocol; nothing from
them is copied.
