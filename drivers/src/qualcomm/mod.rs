//! Qualcomm Snapdragon's coprocessor plumbing (#230): TrustZone's secure channel manager and
//! its authentication service, the split firmware images it checks, RPMh's power votes, the
//! shared memory the processors talk through, GLINK on top of it, and the PMIC GLINK services
//! that report USB-C plugs and the battery on Snapdragon laptops; the SPMI arbiter to the
//! PMICs, their WLED backlight, and RPMh's regulators for a panel's supplies (#232); SMD and
//! the RPM's regulators on older Snapdragons (#234); SMP2P and UCSI over PMIC GLINK (#235);
//! the USB ports' clocks, resets and PHYs (#239).

pub mod gcc;
mod gcc_tables;
pub mod glink;
pub mod mdt;
pub mod pmic_glink;
pub mod rpmh;
pub mod scm;
pub mod smd;
pub mod smd_rpm;
pub mod smem;
pub mod smp2p;
pub mod spmi;
pub mod ucsi_glink;
pub mod usb2_phy;
pub mod usb3_phy;
mod usb3_phy_tables;
pub mod usb_port;
pub mod wled;

/// The device tree `compatible` strings of the audio DSPs (ADSP) EggOS starts, with the PAS
/// peripheral of the firmware and of its device tree image (0 when it has none): the laptops'
/// firmware runs the PMIC GLINK services, the MSM8996's plays the sound (#238).
pub const ADSP_COMPATIBLE: [(&[u8], u32, u32); 3] = [
    (b"qcom,sc8280xp-adsp-pas", 1, 0),
    (b"qcom,x1e80100-adsp-pas", 1, 0x24),
    (MSM8996_ADSP, 1, 0),
];

/// The device tree `compatible` string of the MSM8996's ADSP.
pub const MSM8996_ADSP: &[u8] = b"qcom,msm8996-adsp-pil";

/// The power rails the ADSP needs voted up while it starts.
pub const ADSP_RAILS: [&[u8]; 2] = [b"lcx.lvl", b"lmx.lvl"];
