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
