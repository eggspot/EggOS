# Notice for the MSM8916's LPASS (`qualcomm_lpass.rs`)

The LPAIF's MI2S control and read DMA registers and fields, the quaternary port's DMA interface
number, the DragonBoard 410c's microphone I/O mux bits and the global clock controller's
LPASS clocks (`qualcomm_lpass.rs`, #234) were learned from Linux's `sound/soc/qcom/lpass-cpu.c`,
`lpass-platform.c`, `lpass-apq8016.c`, `lpass-lpaif-reg.h` and `apq8016_sbc.c`,
`drivers/clk/qcom/gcc-msm8916.c` and `clk-rcg2.c`, `drivers/pinctrl/qcom/pinctrl-msm8916.c`
and the device trees `msm8916.dtsi` and `apq8016-sbc.dts` (GPL-2.0, read as facts about the
hardware; nothing is copied). The bit clock's M/N values are the hardware's divider values.
