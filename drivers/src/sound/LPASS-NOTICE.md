# Notice for the MSM8916's LPASS (`qualcomm_lpass.rs`)

The LPAIF's MI2S control and read DMA registers and fields, the quaternary port's DMA interface
number, the DragonBoard 410c's microphone I/O mux bits and the global clock controller's
LPASS clocks (`qualcomm_lpass.rs`, #234) were learned from Linux's `sound/soc/qcom/lpass-cpu.c`,
`lpass-platform.c`, `lpass-apq8016.c`, `lpass-lpaif-reg.h` and `apq8016_sbc.c`,
`drivers/clk/qcom/gcc-msm8916.c` and `clk-rcg2.c`, `drivers/pinctrl/qcom/pinctrl-msm8916.c`
and the device trees `msm8916.dtsi` and `apq8016-sbc.dts` (GPL-2.0, read as facts about the
hardware; nothing is copied). The bit clock's M/N values are the hardware's divider values.

# Notice for the audio DSP's services (`qualcomm_q6.rs`)

The APR packet header, the services' opcodes, parameters and message layouts, the order the port,
the device and the stream are set up in, and the I2S bit clocks' numbers (`qualcomm_q6.rs`, #238)
were learned from Linux's `include/linux/soc/qcom/apr.h`, `drivers/soc/qcom/apr.c` and
`sound/soc/qcom/qdsp6/q6core.c`, `q6afe.c`, `q6adm.c`, `q6asm.c`, `q6asm-dai.c` and `q6routing.c`;
the sound card's links and port numbers from `sound/soc/qcom/apq8096.c`, the device trees
`msm8996.dtsi` and `apq8096-db820c.dts` and `include/dt-bindings/sound/qcom,q6dsp-lpass-ports.h`;
the IOMMU's clock and power votes from `drivers/clk/qcom/gcc-msm8996.c`; the I2S pins from
`drivers/pinctrl/qcom/pinctrl-msm8996.c` (GPL-2.0, read as facts about the hardware and its
firmware; nothing is copied).
