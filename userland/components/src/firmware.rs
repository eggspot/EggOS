//! The vendors' firmware the drivers load (D265): files from a tagged linux-firmware release,
//! each pinned by its SHA-256, that eggspot mirrors in its component store as optional
//! components. None of it is in the repository or the base image: the store build fetches the
//! pinned files, and a machine whose store cannot be reached fetches them from linux-firmware
//! itself, checked against the same pins. Each component carries its files' licence texts and
//! their entries from linux-firmware's `WHENCE`.

use crate::index::{self, Component, File};
use alloc::string::String;
use alloc::vec::Vec;

/// The linux-firmware release the files are pinned to.
pub const LINUX_FIRMWARE_TAG: &str = "20261019";
/// Where linux-firmware publishes a release's files, the fallback source.
pub const UPSTREAM: &str = "https://gitlab.com/kernel-firmware/linux-firmware/-/raw/";
/// The folder the drivers load firmware from.
pub const FIRMWARE_FOLDER: &str = "usr/lib/firmware";
/// The name of the file holding a component's entries from linux-firmware's `WHENCE`.
pub const WHENCE_EXCERPT: &str = "WHENCE";

/// One file of linux-firmware's release, by its path in the release and its SHA-256 in hex.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pinned {
    /// Its path in the release, `intel/iwlwifi/iwlwifi-cc-a0-77.ucode`.
    pub path: &'static str,
    /// Its bytes' SHA-256, in lowercase hex.
    pub sha256: &'static str,
}

/// linux-firmware's list of every file, its driver and its licence.
pub const WHENCE: Pinned = Pinned {
    path: "WHENCE",
    sha256: "0dd59e46f1e5d33d112236b17cb6de9d8f46fbf8fd09685cb474eb70a55f4da1",
};

/// One optional firmware component.
#[derive(Debug)]
pub struct FirmwareComponent {
    /// Its name, `wifi-firmware`.
    pub name: &'static str,
    /// Its title.
    pub title: &'static str,
    /// One line about it.
    pub summary: &'static str,
    /// The sentence the remove confirmation shows.
    pub on_remove: &'static str,
    /// The folder below [`FIRMWARE_FOLDER`] it owns, which the base links into it.
    pub folder: &'static str,
    /// The architectures whose machines carry the devices.
    pub arches: &'static [&'static str],
    /// The firmware files.
    pub files: &'static [Pinned],
    /// The licence texts that cover them.
    pub licences: &'static [Pinned],
}

/// Every firmware component the store offers.
pub const COMPONENTS: [FirmwareComponent; 3] = [
    FirmwareComponent {
        name: "wifi-firmware",
        title: "Intel Wi-Fi firmware",
        summary: "Firmware for Intel Wi-Fi 6 and 6E adapters (AX200, AX201, AX210, AX211)",
        on_remove: "Intel Wi-Fi adapters stop working until it is installed again.",
        folder: "intel/iwlwifi",
        arches: &["x86_64"],
        files: &[
            Pinned {
                path: "intel/iwlwifi/iwlwifi-cc-a0-77.ucode",
                sha256: "1866a58a1daee56b120362122d5f7548b443b53d33f2558a7e4407d58fd27dab",
            },
            Pinned {
                path: "intel/iwlwifi/iwlwifi-QuZ-a0-hr-b0-77.ucode",
                sha256: "39d79587dd035bc84172b6bcf6de81217560088b0ceb06304d5121ba56db8d83",
            },
            Pinned {
                path: "intel/iwlwifi/iwlwifi-Qu-b0-hr-b0-77.ucode",
                sha256: "df005896aafdf5eb9c427033781890a58c7ab97a8dc1e1ea6b8df4eefc033a9d",
            },
            Pinned {
                path: "intel/iwlwifi/iwlwifi-Qu-c0-hr-b0-77.ucode",
                sha256: "a250e179666288396e19ff15c307edfe8f089341c8713a22b457b7304fc1a6fe",
            },
            Pinned {
                path: "intel/iwlwifi/iwlwifi-ty-a0-gf-a0-77.ucode",
                sha256: "fd8977dbfacfe50b8a6601479aa9ffd21d01e274e4a9efd13935dd9d667fd45b",
            },
            Pinned {
                path: "intel/iwlwifi/iwlwifi-ty-a0-gf-a0.pnvm",
                sha256: "9697e327f8171454b3c19b1ec9449753d5b934d4e91722f469616818a6d477b0",
            },
            Pinned {
                path: "intel/iwlwifi/iwlwifi-so-a0-gf-a0-77.ucode",
                sha256: "87590ea9535a8939fddb296bc7622f3a900f28f47b45cb4e435a2a1d5f496ccd",
            },
            Pinned {
                path: "intel/iwlwifi/iwlwifi-so-a0-gf-a0.pnvm",
                sha256: "78abe08cf33bc209b96a887c7e3db8855a1d9650edacf849c4fa0d4596bcfac5",
            },
        ],
        licences: &[Pinned {
            path: "LICENSES/LICENCE.iwlwifi_firmware",
            sha256: "16d5040c7cf851fc693b7542e20870935b99802533ea1bfd231c377a2305e5c5",
        }],
    },
    FirmwareComponent {
        name: "display-firmware",
        title: "Intel display firmware",
        summary: "Display power-saving firmware for Intel graphics (Tiger Lake to Meteor Lake)",
        on_remove: "Intel displays still work, without their deepest power saving.",
        folder: "i915",
        arches: &["x86_64"],
        files: &[
            Pinned {
                path: "i915/tgl_dmc_ver2_12.bin",
                sha256: "3c013ef0ad96ba73aee8e5bd04a8e27cc9b1c6e9183b1a83ce124485f325afca",
            },
            Pinned {
                path: "i915/adls_dmc_ver2_01.bin",
                sha256: "96e426ed7e80f0cc6644ada1928f4d02b163ff59b14b2339aa28a374d65a5b19",
            },
            Pinned {
                path: "i915/adlp_dmc.bin",
                sha256: "3516de2e134ddcf3b319c75d2e437779fecbd58cbb77234bd6f297c544e92ccb",
            },
            Pinned {
                path: "i915/mtl_dmc.bin",
                sha256: "1b3b826195d50fae6611d29e0eb348e641a3ada3e0436ee0b987124f47a0e0db",
            },
        ],
        licences: &[Pinned {
            path: "LICENSES/LICENSE.i915",
            sha256: "8542aeabf2761935122d693561e16766ce1bcc2b0d003204f9040b7d6d929f2e",
        }],
    },
    FirmwareComponent {
        name: "amd-gpu-firmware",
        title: "AMD graphics firmware",
        summary: "Firmware for AMD graphics from Radeon Vega to the RX 9000 series: 3D, games and power saving",
        on_remove: "AMD graphics still show the desktop, without 3D and without their power saving.",
        folder: "amdgpu",
        arches: &["x86_64", "aarch64"],
        files: &[
            Pinned {
                path: "amdgpu/beige_goby_ce.bin",
                sha256: "13aecf0a22dbc3071ade01355b27a4f90a0f46fc699064ab63e08392e65bbeab",
            },
            Pinned {
                path: "amdgpu/beige_goby_dmcub.bin",
                sha256: "286458c7911172734dd514631dcfba9690c2242f24f9be72afd6b56c0341974a",
            },
            Pinned {
                path: "amdgpu/beige_goby_me.bin",
                sha256: "a133027a81b728409ffcd38ca1d37b87c40f24d1d336697ff80b04ff36b6287c",
            },
            Pinned {
                path: "amdgpu/beige_goby_mec.bin",
                sha256: "387f8d2926c8b81cc87a6a200879ba334a373aa04f757d233c2af8b4a3b005fa",
            },
            Pinned {
                path: "amdgpu/beige_goby_mec2.bin",
                sha256: "387f8d2926c8b81cc87a6a200879ba334a373aa04f757d233c2af8b4a3b005fa",
            },
            Pinned {
                path: "amdgpu/beige_goby_pfp.bin",
                sha256: "3b655d0dea35ccbd1352414e64bc933f7ff4f84eda40b382681863fa35c20a85",
            },
            Pinned {
                path: "amdgpu/beige_goby_rlc.bin",
                sha256: "9208c221ef15175cd52c66c0473f603544e5cff2c2d00914dadd6913ef5f2c03",
            },
            Pinned {
                path: "amdgpu/beige_goby_sdma.bin",
                sha256: "61c4352b22f28f493ced87d1725fc2c3f985fb3889ae8da13da91bc507683f60",
            },
            Pinned {
                path: "amdgpu/beige_goby_smc.bin",
                sha256: "f3489486b8cbd2e4cb5298cd5fbc8a90f1d885e07f8bd356addafad0be5303d5",
            },
            Pinned {
                path: "amdgpu/beige_goby_sos.bin",
                sha256: "cdee142c0f33d9a3f956edf04019a11a4dd3a1c48eea6da91913fafa045857f0",
            },
            Pinned {
                path: "amdgpu/dcn_3_1_4_dmcub.bin",
                sha256: "454d3eb73045d0a46f9014c42c76df9e65ae9e5da45b8c331584443fe49a8516",
            },
            Pinned {
                path: "amdgpu/dcn_3_1_5_dmcub.bin",
                sha256: "035015964e5a33514201b50f43cc0643550cbee811be20da9f5e31ef6f405d76",
            },
            Pinned {
                path: "amdgpu/dcn_3_1_6_dmcub.bin",
                sha256: "4bb41cc282d4817b33a62d4bc5ed6787a097a171fd5558498c6f0bc39db7552a",
            },
            Pinned {
                path: "amdgpu/dcn_3_2_0_dmcub.bin",
                sha256: "82713e08816638b8135a3e1b8ce670762a7174c623e10cdcd18ea036604e85bb",
            },
            Pinned {
                path: "amdgpu/dcn_3_2_1_dmcub.bin",
                sha256: "3648f36b7d0ffbb0fa29ddb61b5637d8fc837669093b5bb9098bdc69fed5e010",
            },
            Pinned {
                path: "amdgpu/dcn_3_5_1_dmcub.bin",
                sha256: "9903b94852601b1e6071906ee821f140e423a98ef814b88b6ac39dd7e2b0c766",
            },
            Pinned {
                path: "amdgpu/dcn_3_5_dmcub.bin",
                sha256: "d6fd4f73fe46c4726bbe9bd7aa40f29482bd8a635dd8421c9d111a16918596ae",
            },
            Pinned {
                path: "amdgpu/dcn_3_6_dmcub.bin",
                sha256: "cb32cc68594aa6dd729b8cdb5362b0b4679381f689ffbd7c91882b025eee127e",
            },
            Pinned {
                path: "amdgpu/dcn_4_0_1_dmcub.bin",
                sha256: "74b567655ac89bfe03389b660e973dc3c067aebd464c6389a071662cfbe6237f",
            },
            Pinned {
                path: "amdgpu/dimgrey_cavefish_ce.bin",
                sha256: "5ca83eb729c449d14a474c1bd5d29cdd3ba331f678a2013c4abf3b56a7b2bccb",
            },
            Pinned {
                path: "amdgpu/dimgrey_cavefish_dmcub.bin",
                sha256: "286458c7911172734dd514631dcfba9690c2242f24f9be72afd6b56c0341974a",
            },
            Pinned {
                path: "amdgpu/dimgrey_cavefish_me.bin",
                sha256: "2a7987abc4e5b358588e3db667096fd8021a0b6e75d79a4b953695561e6361b3",
            },
            Pinned {
                path: "amdgpu/dimgrey_cavefish_mec.bin",
                sha256: "68bda4aa94d7408943080952c881560f853bdb13192857d7363e2d85d135e84c",
            },
            Pinned {
                path: "amdgpu/dimgrey_cavefish_mec2.bin",
                sha256: "68bda4aa94d7408943080952c881560f853bdb13192857d7363e2d85d135e84c",
            },
            Pinned {
                path: "amdgpu/dimgrey_cavefish_pfp.bin",
                sha256: "94a9a434c100209aa0b9d4ff5b023e91943d14a3d73e652b7ae0309d8a6ea8b9",
            },
            Pinned {
                path: "amdgpu/dimgrey_cavefish_rlc.bin",
                sha256: "4ad937c4c2e165acf9ab47dec33a801bc75901b85615921eb23835594ba4eeca",
            },
            Pinned {
                path: "amdgpu/dimgrey_cavefish_sdma.bin",
                sha256: "7f645b4aaed29dab5db54f5dd6ced67e16bffa0e877769f88b4040a8dbe93f9c",
            },
            Pinned {
                path: "amdgpu/dimgrey_cavefish_smc.bin",
                sha256: "cc822ff5d95b8f8fbc0856138c08e462027dcd90c0ac6cf33d5ce34888731d00",
            },
            Pinned {
                path: "amdgpu/dimgrey_cavefish_sos.bin",
                sha256: "ec4ac3c065b814ad164eb6d19f2009c225baed0eb52a7bcbaae324c4b0be11b2",
            },
            Pinned {
                path: "amdgpu/gc_10_3_6_ce.bin",
                sha256: "ed5fe8488d16ecc0923ff34afe8aa67177d5e1f3242e1de48ef1643b263ba33b",
            },
            Pinned {
                path: "amdgpu/gc_10_3_6_me.bin",
                sha256: "776d2299bc4f3abffd4a7999f5a21a4e38aced8b6b4c199a83610dbabf08176d",
            },
            Pinned {
                path: "amdgpu/gc_10_3_6_mec.bin",
                sha256: "7003c4a77537e9edaf67064104cd9371fac38a84f71f948349140b28d3c210e8",
            },
            Pinned {
                path: "amdgpu/gc_10_3_6_mec2.bin",
                sha256: "7003c4a77537e9edaf67064104cd9371fac38a84f71f948349140b28d3c210e8",
            },
            Pinned {
                path: "amdgpu/gc_10_3_6_pfp.bin",
                sha256: "042f5d2d223aac6a62b500a47d0d0bf33984200110da0ffca4fe5df9a96571c0",
            },
            Pinned {
                path: "amdgpu/gc_10_3_6_rlc.bin",
                sha256: "acfbac75c0dcfbfe40e222640ef17eb3dc8d206d30bc3863f275f2dd1cb132a5",
            },
            Pinned {
                path: "amdgpu/gc_10_3_7_ce.bin",
                sha256: "50415ecc31306104d3f8bf1c19fc7680e1b478f85a48445b4d02ba8dca5576de",
            },
            Pinned {
                path: "amdgpu/gc_10_3_7_me.bin",
                sha256: "9eb0b56e9bcc9dad5d53437b162226fcb37e5df102832260f1232832f3658edf",
            },
            Pinned {
                path: "amdgpu/gc_10_3_7_mec.bin",
                sha256: "ee58a523375bcf5b89400b32b801f95e182b632a26bce4f2bed5c07928d486dc",
            },
            Pinned {
                path: "amdgpu/gc_10_3_7_mec2.bin",
                sha256: "ee58a523375bcf5b89400b32b801f95e182b632a26bce4f2bed5c07928d486dc",
            },
            Pinned {
                path: "amdgpu/gc_10_3_7_pfp.bin",
                sha256: "3ae29aac3f424f7de97f82ce7158beba69509afb2dcbf1a428dc315df474a524",
            },
            Pinned {
                path: "amdgpu/gc_10_3_7_rlc.bin",
                sha256: "a02585ebe3b36d942e883057119572d9497600c52fc65b8a523487eb65d874f2",
            },
            Pinned {
                path: "amdgpu/gc_11_0_0_imu.bin",
                sha256: "b4f8fc056b45709a6abf48e7885fb1b4ab8d3cc092cbfa2c554a78564a6403bc",
            },
            Pinned {
                path: "amdgpu/gc_11_0_0_me.bin",
                sha256: "f274dc44529d749b1a9fa06276b8f32a2968a16ae801896bd11c53b234cc8e1b",
            },
            Pinned {
                path: "amdgpu/gc_11_0_0_mec.bin",
                sha256: "da5903d0d11566f4c808a8b9e8f7abba0a86959610e5f598d508ebd15d1d3ee8",
            },
            Pinned {
                path: "amdgpu/gc_11_0_0_mes1.bin",
                sha256: "8740d9a3bcdcd0be0f0482ec7db79007a11a6e8357aa957673286cb13df8dac0",
            },
            Pinned {
                path: "amdgpu/gc_11_0_0_mes_2.bin",
                sha256: "d29eaf0b99af83785f9d8cfe3ce791f0fb1ea426b2f5f0a756a50d3edb06c957",
            },
            Pinned {
                path: "amdgpu/gc_11_0_0_pfp.bin",
                sha256: "d57b34a2bd45c1c944834df16655612f5b3e34f59649cab138cc3095891f61b3",
            },
            Pinned {
                path: "amdgpu/gc_11_0_0_rlc.bin",
                sha256: "dabd49039772d02f5fd5e48dc21d35ad52a6b1283b470dabca86ca159c4c7c8e",
            },
            Pinned {
                path: "amdgpu/gc_11_0_1_imu.bin",
                sha256: "ac71f4eec713fc35b4a1fe27531e3eb04edd81eeac2cef64df01ac50d8510805",
            },
            Pinned {
                path: "amdgpu/gc_11_0_1_me.bin",
                sha256: "62c5e749ad848941e5d8b85f66eeb2b969ee82919724dfd94dbf6e354be8befc",
            },
            Pinned {
                path: "amdgpu/gc_11_0_1_mec.bin",
                sha256: "b0a4006b3934adc1d7996e6d901206dea37203b4839debe4a5ed4e393a615cbb",
            },
            Pinned {
                path: "amdgpu/gc_11_0_1_mes1.bin",
                sha256: "3a8b60ea88b7adbbc71da0ddee0370d5d65c1d66186fd4f4ba9d16a854b24db8",
            },
            Pinned {
                path: "amdgpu/gc_11_0_1_mes_2.bin",
                sha256: "962f56c7e661479e3cabf89c1fcd6344f10cfa8b8d1f672fc445bb21414c1392",
            },
            Pinned {
                path: "amdgpu/gc_11_0_1_pfp.bin",
                sha256: "449c72cae1c57838185197ad4003aeee7ccbdba892a28bb2624d9e85f57a2df1",
            },
            Pinned {
                path: "amdgpu/gc_11_0_1_rlc.bin",
                sha256: "5f07dc1f0a75ecd9cb56d805ea869184a50ed9e43d811ebf833b8906534650ef",
            },
            Pinned {
                path: "amdgpu/gc_11_0_2_imu.bin",
                sha256: "9befca62b0b0cfd252c3df4a9edca295526f4d43821cd99a6326454995a6ca2d",
            },
            Pinned {
                path: "amdgpu/gc_11_0_2_me.bin",
                sha256: "86b48ea19b01a7b5529da3eb1d65f5848b39159f1313c05cddd18feb73dd9651",
            },
            Pinned {
                path: "amdgpu/gc_11_0_2_mec.bin",
                sha256: "eabe3bcfd2dc3520cec7f2205b5666c2e2ef4b5aeda0ac6c02b456b3794d10d7",
            },
            Pinned {
                path: "amdgpu/gc_11_0_2_mes1.bin",
                sha256: "ac0db48108090dd64b0f1dd6f9c6fe4e6912ea17432914ec1fc5aaba8be5e4dc",
            },
            Pinned {
                path: "amdgpu/gc_11_0_2_mes_2.bin",
                sha256: "ba078ce093244ac5e086d5968e912cb70676212f3557b164691f62660047d4bb",
            },
            Pinned {
                path: "amdgpu/gc_11_0_2_pfp.bin",
                sha256: "7fb5ae619395caafda0697310cce04a07e8583035dd517c660d43e45cdbe0dc2",
            },
            Pinned {
                path: "amdgpu/gc_11_0_2_rlc.bin",
                sha256: "b43eb2fd0600f50a1a5796bc9983d6b39b5c20960234920f5e89cb362193e0b8",
            },
            Pinned {
                path: "amdgpu/gc_11_0_3_imu.bin",
                sha256: "beaf704d5acdf4623456b0d0cbcea8b8e428058340cd922a259a9045f5c457a3",
            },
            Pinned {
                path: "amdgpu/gc_11_0_3_me.bin",
                sha256: "bd6082c77e46e3a486971fe89387e58176a4bfeb305947178decbbd66d4ceacc",
            },
            Pinned {
                path: "amdgpu/gc_11_0_3_mec.bin",
                sha256: "cbe3923386648d279890b7da481c4fd5f0a40c1851894fe636a1f371cde126ab",
            },
            Pinned {
                path: "amdgpu/gc_11_0_3_mes1.bin",
                sha256: "246284786bfb5d30bbe4a5270c15d1186afffa68be1d7edf3780c7962872e6be",
            },
            Pinned {
                path: "amdgpu/gc_11_0_3_mes_2.bin",
                sha256: "ea46b434b2662dbd4ba84cc4e5c63cec1571b7516b929080e87a113a04e207d7",
            },
            Pinned {
                path: "amdgpu/gc_11_0_3_pfp.bin",
                sha256: "981818a6f611afd24f4f48dacd4ba6ba589f9f97bf36ac64300130ec97052b39",
            },
            Pinned {
                path: "amdgpu/gc_11_0_3_rlc.bin",
                sha256: "890d8e0123efb40c0179dd8ac3e9af073a0b87cbbccfec1db54e5ed2315a8d39",
            },
            Pinned {
                path: "amdgpu/gc_11_0_4_imu.bin",
                sha256: "ac71f4eec713fc35b4a1fe27531e3eb04edd81eeac2cef64df01ac50d8510805",
            },
            Pinned {
                path: "amdgpu/gc_11_0_4_me.bin",
                sha256: "e310c7293da21f8042fb60b867cc97107191e21104e1a73523fa7bc3f1176e5f",
            },
            Pinned {
                path: "amdgpu/gc_11_0_4_mec.bin",
                sha256: "9b73415db92b185450ff769db4f66636794343e9f968335d62fea6c8142f5e38",
            },
            Pinned {
                path: "amdgpu/gc_11_0_4_mes1.bin",
                sha256: "a213a350546abaab3c76fa79271d5e551dc3df56cf8e2cb3d28754bacf508347",
            },
            Pinned {
                path: "amdgpu/gc_11_0_4_mes_2.bin",
                sha256: "c6f3be38e4ce7194f7e9f4d074ac33393ca53616083c526401563669fc79e986",
            },
            Pinned {
                path: "amdgpu/gc_11_0_4_pfp.bin",
                sha256: "e475f7e1afd6d475c164f109446bdb76c37bb02db45b945fe17ceb7a80cd984f",
            },
            Pinned {
                path: "amdgpu/gc_11_0_4_rlc.bin",
                sha256: "257ced82d7bec41249b06592ee0c44fb8f9262de2c6af9c52dc6f6a8a702063e",
            },
            Pinned {
                path: "amdgpu/gc_11_5_0_imu.bin",
                sha256: "469add57cafead90ab1953d6039cd8e39bc50dfd78aa5fd78f019ccf66a0af41",
            },
            Pinned {
                path: "amdgpu/gc_11_5_0_me.bin",
                sha256: "338019a1fcdab39729e3f492ffc9f5970c2c81b12c8a4f431494ca28cfdadedf",
            },
            Pinned {
                path: "amdgpu/gc_11_5_0_mec.bin",
                sha256: "5e022bae6638967d82e2b1077e3024f52bc83b3cb850aa31fba51469c7517c4c",
            },
            Pinned {
                path: "amdgpu/gc_11_5_0_mes1.bin",
                sha256: "c0ae823eb2f3801ba4f0115ff79711ed90a21e224a1f6b430b65ff5496f4225f",
            },
            Pinned {
                path: "amdgpu/gc_11_5_0_mes_2.bin",
                sha256: "f1ba70e8f45f0f1eb1c5a450b766adf5fc4f772c255d49a64682a6577153f5db",
            },
            Pinned {
                path: "amdgpu/gc_11_5_0_pfp.bin",
                sha256: "82ccf0265d841351183b011a79422799431f0c11f6d11165d64d7dfe404bda31",
            },
            Pinned {
                path: "amdgpu/gc_11_5_0_rlc.bin",
                sha256: "0dc8b6ef5530a4a53938c8baa0d49cd458607d95233237859fa98d44feb3e985",
            },
            Pinned {
                path: "amdgpu/gc_11_5_1_imu.bin",
                sha256: "0aaca8a01b2237fca1b3c0cd082b5e12a271df334ff368bbf8e2be17f192b785",
            },
            Pinned {
                path: "amdgpu/gc_11_5_1_me.bin",
                sha256: "4c4dd30c22d4f7f2c5d3a19c645f505e30cdac115a91c65791e2651b22932175",
            },
            Pinned {
                path: "amdgpu/gc_11_5_1_mec.bin",
                sha256: "e49964d5e58686c53e66d98d4e3b9fab70e98fad3b28379c6e60aed03c83ee80",
            },
            Pinned {
                path: "amdgpu/gc_11_5_1_mes1.bin",
                sha256: "02edbd9fe20ff73977046c5159a92187447dd5e9cb11b0a7be6343e2df40db20",
            },
            Pinned {
                path: "amdgpu/gc_11_5_1_mes_2.bin",
                sha256: "588c11015b4bfdd81ff814c96d059552d204942f1beb772aeb5d46d006e35945",
            },
            Pinned {
                path: "amdgpu/gc_11_5_1_pfp.bin",
                sha256: "633404d8db1dc03fe997f7d0d0e15ef908069727abaf9de55841be3f3c97348b",
            },
            Pinned {
                path: "amdgpu/gc_11_5_1_rlc.bin",
                sha256: "92731ecabbeb77865fb71787b4268dc738a58779f1190bdc2056482cb88a08f6",
            },
            Pinned {
                path: "amdgpu/gc_11_5_2_imu.bin",
                sha256: "fb684842839c61a0706a19df8e15eb8afc17e20c14267eb71e7d7d824c180acf",
            },
            Pinned {
                path: "amdgpu/gc_11_5_2_me.bin",
                sha256: "cab2999186d26c0e9a3d46b5a43d2854d88be880cb764c096ad2b43038566384",
            },
            Pinned {
                path: "amdgpu/gc_11_5_2_mec.bin",
                sha256: "9691d7bff5d2c933d8eecb7d171635612a76a2dd1441cffcd65a8a02bdb5a2c5",
            },
            Pinned {
                path: "amdgpu/gc_11_5_2_mes1.bin",
                sha256: "b1bae04df479014e601c8a67ea17befd81ab67fd9300aa604085172ef816b9e8",
            },
            Pinned {
                path: "amdgpu/gc_11_5_2_mes_2.bin",
                sha256: "cb5cd48191809aa8a2290a79d5e3fc2a540b2ed1f57a753c2f0f28915743d1cd",
            },
            Pinned {
                path: "amdgpu/gc_11_5_2_pfp.bin",
                sha256: "baee1456dd1800cdaedd4998c2dd7d76cdc0cf0ec928679fe67b02485905ea2c",
            },
            Pinned {
                path: "amdgpu/gc_11_5_2_rlc.bin",
                sha256: "c9ad70b8ac309257cb8929bb6b4efa6b551ec1e5229d7a419332a9797f31fc9e",
            },
            Pinned {
                path: "amdgpu/gc_11_5_3_imu.bin",
                sha256: "fb684842839c61a0706a19df8e15eb8afc17e20c14267eb71e7d7d824c180acf",
            },
            Pinned {
                path: "amdgpu/gc_11_5_3_me.bin",
                sha256: "94e2d74e834725b3d51e03e830160e95c56f3a31e93f5d61c852afd8fe8cc779",
            },
            Pinned {
                path: "amdgpu/gc_11_5_3_mec.bin",
                sha256: "d368f3886b9245dd0d21d57fccfd8aa7e872c2564e23f292abe735348121277e",
            },
            Pinned {
                path: "amdgpu/gc_11_5_3_mes1.bin",
                sha256: "b1bae04df479014e601c8a67ea17befd81ab67fd9300aa604085172ef816b9e8",
            },
            Pinned {
                path: "amdgpu/gc_11_5_3_mes_2.bin",
                sha256: "cb5cd48191809aa8a2290a79d5e3fc2a540b2ed1f57a753c2f0f28915743d1cd",
            },
            Pinned {
                path: "amdgpu/gc_11_5_3_pfp.bin",
                sha256: "fee840b049b5e082215df72a93fad80a64f07ef6f638408a2d56fae97449a2cb",
            },
            Pinned {
                path: "amdgpu/gc_11_5_3_rlc.bin",
                sha256: "10a68940c6258d5818d9c05fd98eb0ccc8d5aee99b2769fbad30e5abd0d9327e",
            },
            Pinned {
                path: "amdgpu/gc_12_0_0_imu.bin",
                sha256: "aa15e5b3156bffc45e0c50bccbcd364fbd3f958531b695b7487a803d780b8328",
            },
            Pinned {
                path: "amdgpu/gc_12_0_0_me.bin",
                sha256: "c288e326b9a5ccccac377455db3c25ace047a42a8e9e5a2239b5554dd2a9a9e7",
            },
            Pinned {
                path: "amdgpu/gc_12_0_0_mec.bin",
                sha256: "9b0788eb46efa7d53a1d87cfe3031cd403ec1eef04314af2a55257883a4560d1",
            },
            Pinned {
                path: "amdgpu/gc_12_0_0_pfp.bin",
                sha256: "cb6eb3ce40c79b0ada234b70ed038983627af78287afd7e5e26123dbcf7e79f8",
            },
            Pinned {
                path: "amdgpu/gc_12_0_0_rlc.bin",
                sha256: "6436b582734a413456fff3d3c7195e71cc9e78a7ed31ee21c83ffd6fae1ad186",
            },
            Pinned {
                path: "amdgpu/gc_12_0_0_uni_mes.bin",
                sha256: "309d60ad4a0210f8a68e27cae88beddb22b5ae900d70848b1e8ca0eac9d1decd",
            },
            Pinned {
                path: "amdgpu/gc_12_0_1_imu.bin",
                sha256: "b3b301fb636efc77b63ce4d2ced0f90c851d03c19681852faa45598e6f5773fd",
            },
            Pinned {
                path: "amdgpu/gc_12_0_1_me.bin",
                sha256: "fd5eb0f205a3bb7ec41f42e83a54bdc69151706b02bbee073fa775b8270e4bec",
            },
            Pinned {
                path: "amdgpu/gc_12_0_1_mec.bin",
                sha256: "83fe5e7bffe639ec9771219cde5c9809689168f769b147c86dfd5a1ca991c1a2",
            },
            Pinned {
                path: "amdgpu/gc_12_0_1_pfp.bin",
                sha256: "490bcd26a62e389b3f58acf5c087d324d2324b3188797ff6a36b7a6cdf1ca9ff",
            },
            Pinned {
                path: "amdgpu/gc_12_0_1_rlc.bin",
                sha256: "6ba4459532246a5c415d3cb33c9b1248294e48f67b827e2accb292a8d1a5c0ec",
            },
            Pinned {
                path: "amdgpu/gc_12_0_1_uni_mes.bin",
                sha256: "309d60ad4a0210f8a68e27cae88beddb22b5ae900d70848b1e8ca0eac9d1decd",
            },
            Pinned {
                path: "amdgpu/green_sardine_ce.bin",
                sha256: "3bba10cff48ec51eb63e78078456596258c9fea2e8b38d91d02be66c0aca70fd",
            },
            Pinned {
                path: "amdgpu/green_sardine_dmcub.bin",
                sha256: "1c9d74c58dd14dacd6d4a330dcf9820b2263d6a7d39fa54c826636a797b4b6a8",
            },
            Pinned {
                path: "amdgpu/green_sardine_me.bin",
                sha256: "671af908c8d631e659895d62db2e6bffc1d2c87d6db4c08246be0216f468fb9c",
            },
            Pinned {
                path: "amdgpu/green_sardine_mec.bin",
                sha256: "0e4c6712f75af494c3fd70386bc07739cab3aafd77c4fe8efb46c0bc1ae4eba6",
            },
            Pinned {
                path: "amdgpu/green_sardine_mec2.bin",
                sha256: "0e4c6712f75af494c3fd70386bc07739cab3aafd77c4fe8efb46c0bc1ae4eba6",
            },
            Pinned {
                path: "amdgpu/green_sardine_pfp.bin",
                sha256: "94e1474b3c8d422e35661d2d584297d891464c173ebf4ad45536277bdf7bdcdc",
            },
            Pinned {
                path: "amdgpu/green_sardine_rlc.bin",
                sha256: "66f4397c2e9d19af245f9da290c8678eb1a51cc815fa7864a9383c2cd0db319d",
            },
            Pinned {
                path: "amdgpu/green_sardine_sdma.bin",
                sha256: "cba8658ea950a99115ca46ee88c9622240632a0ca1731abbcd18b6d9be9e09de",
            },
            Pinned {
                path: "amdgpu/navi10_ce.bin",
                sha256: "f29dc48a371fc27a41a9c29afbbe4668c5655a73d917c3ff833c2dbbe546fd3a",
            },
            Pinned {
                path: "amdgpu/navi10_me.bin",
                sha256: "44bbf5fa1d0fc04a1b5ebc5159b8139a93c8a5026ffa5801c3ce17ab0a51fd42",
            },
            Pinned {
                path: "amdgpu/navi10_mec.bin",
                sha256: "5883403c6bdfdf10b4ad7870b6111f95fb09374f937f964d7bd9f4bc72743b0f",
            },
            Pinned {
                path: "amdgpu/navi10_mec2.bin",
                sha256: "5883403c6bdfdf10b4ad7870b6111f95fb09374f937f964d7bd9f4bc72743b0f",
            },
            Pinned {
                path: "amdgpu/navi10_pfp.bin",
                sha256: "6245765e4dfd86bff9ae99abdf1829f1d68e64ff71ea4c34d23c6f197f14aba4",
            },
            Pinned {
                path: "amdgpu/navi10_rlc.bin",
                sha256: "1f52478fb78dee904361b93ad67955fcff151bb7a7772bbfbd2c448c814be1f5",
            },
            Pinned {
                path: "amdgpu/navi10_sdma.bin",
                sha256: "1f06e4691b730191ba9e22647c6c4bec231dbe5ca0e1bfcacf35fb7b790119f0",
            },
            Pinned {
                path: "amdgpu/navi10_sdma1.bin",
                sha256: "1f474ed127b33cc41fb610e9c3b276b6bc9688b700d4e2987cdc72603eebc429",
            },
            Pinned {
                path: "amdgpu/navi10_smc.bin",
                sha256: "49ed339d0ff71fe64347380ee12b00c3c69a546f454bcd4323c411c72fe6fb2e",
            },
            Pinned {
                path: "amdgpu/navi10_sos.bin",
                sha256: "3112ea8519545ac89c1623e2e08e841a6a9bc31c2aab2f9b787979e51277e395",
            },
            Pinned {
                path: "amdgpu/navi12_ce.bin",
                sha256: "629cb46be3d7a41047436489a0ff1fb278301d972063edefb8ad6bf1aa23dea4",
            },
            Pinned {
                path: "amdgpu/navi12_me.bin",
                sha256: "b03aa30b4dda3173d1bec0cfa30bcc3ad759ea1c19b5d80ee54b2edbc571f4eb",
            },
            Pinned {
                path: "amdgpu/navi12_mec.bin",
                sha256: "71ba78d34879d0292d09221a3a624012e7f24f7d97efbf1549e078b1804a83ec",
            },
            Pinned {
                path: "amdgpu/navi12_mec2.bin",
                sha256: "71ba78d34879d0292d09221a3a624012e7f24f7d97efbf1549e078b1804a83ec",
            },
            Pinned {
                path: "amdgpu/navi12_pfp.bin",
                sha256: "8f977d40665aa1d4fed9f74b0a44f07555a008f125c4e5e6527a10ee51c5d555",
            },
            Pinned {
                path: "amdgpu/navi12_rlc.bin",
                sha256: "c6d790e83db903cde2fd78e635e080fd0e5cd2bfcbf560d1dacd839f0a2c758b",
            },
            Pinned {
                path: "amdgpu/navi12_sdma.bin",
                sha256: "d2b0c674c777912e8581f9275b3555f4fafda09dd957bd5ddaedc438f6ce6a33",
            },
            Pinned {
                path: "amdgpu/navi12_sdma1.bin",
                sha256: "f657869e0a315a33e056955ad5a9496542ac57ef505db94023753cb2fe56acb3",
            },
            Pinned {
                path: "amdgpu/navi12_smc.bin",
                sha256: "b91ec559e28160a96a92ca48d8d7e9ebc7aafdab22857ddda5daf13a5d97a550",
            },
            Pinned {
                path: "amdgpu/navi12_sos.bin",
                sha256: "a93ea08dfe4b6f90b241f713f8268392b2e0340898ab8d4800c02b4ee91a9223",
            },
            Pinned {
                path: "amdgpu/navi14_ce.bin",
                sha256: "4d239c4e8b3e90088955ece6ca80d6e840503f151f9d987c172a76025029fd5f",
            },
            Pinned {
                path: "amdgpu/navi14_ce_wks.bin",
                sha256: "ad71bd45d2633a6edcbc0ad5e3678d89aafd6ac43b534f926631ac10cf9561bf",
            },
            Pinned {
                path: "amdgpu/navi14_me.bin",
                sha256: "bc1288d34084ebca95bd27b882421776c2d0481ec0597733903507a884db55de",
            },
            Pinned {
                path: "amdgpu/navi14_me_wks.bin",
                sha256: "e54cdc80c4200d79e4192770c9525317a793d7ebe4e9aee428aa9f973bc9bb93",
            },
            Pinned {
                path: "amdgpu/navi14_mec.bin",
                sha256: "d2f023d29c361dfe1e0ff37d707dc3aa70b715b2359a2dbcaf5603d6fa1f2c61",
            },
            Pinned {
                path: "amdgpu/navi14_mec2.bin",
                sha256: "d2f023d29c361dfe1e0ff37d707dc3aa70b715b2359a2dbcaf5603d6fa1f2c61",
            },
            Pinned {
                path: "amdgpu/navi14_mec2_wks.bin",
                sha256: "a9de11614b93155160bd871ad02701a5b57f1511b52842b90b55ba08d44e607a",
            },
            Pinned {
                path: "amdgpu/navi14_mec_wks.bin",
                sha256: "a9de11614b93155160bd871ad02701a5b57f1511b52842b90b55ba08d44e607a",
            },
            Pinned {
                path: "amdgpu/navi14_pfp.bin",
                sha256: "2da97a1c3677a2d2f30b277be14ea702b9100fc884d2181c1978ff7e186e911c",
            },
            Pinned {
                path: "amdgpu/navi14_pfp_wks.bin",
                sha256: "4e6af22e38a9ea14194bf61a2ce285dda646c5296ae131205a96e83eefe1ccca",
            },
            Pinned {
                path: "amdgpu/navi14_rlc.bin",
                sha256: "e439e49583634005e0455d78565d97382c2c751e5a1ce079e1c724d4e9f32560",
            },
            Pinned {
                path: "amdgpu/navi14_sdma.bin",
                sha256: "b86560000000a8cb7b1cd0f9f7211d204b547d2849212c7f051b63cba9f177ab",
            },
            Pinned {
                path: "amdgpu/navi14_sdma1.bin",
                sha256: "b69fb6cee714091e026fd39b72386b42718098e3da4cf1e90e748cba23e00144",
            },
            Pinned {
                path: "amdgpu/navi14_smc.bin",
                sha256: "ffffaa9068ff481b653dc129abb13b7723a3d3d480b81685e90d0bf84751ea7a",
            },
            Pinned {
                path: "amdgpu/navi14_sos.bin",
                sha256: "bb1ab24b6f4ce4b537e8555402bfc15f2d07bc46285c8dee8e5c0ba888c41653",
            },
            Pinned {
                path: "amdgpu/navy_flounder_ce.bin",
                sha256: "6d62d58b9996135852e33610108906ba3c4f69026f20cfa4f455f0d50af23fca",
            },
            Pinned {
                path: "amdgpu/navy_flounder_dmcub.bin",
                sha256: "286458c7911172734dd514631dcfba9690c2242f24f9be72afd6b56c0341974a",
            },
            Pinned {
                path: "amdgpu/navy_flounder_me.bin",
                sha256: "73c895203323ae1630b2b59688c6df2829499fd18543c3d2f3bfd94c861d4dd3",
            },
            Pinned {
                path: "amdgpu/navy_flounder_mec.bin",
                sha256: "f615b304e42a1ffe30a3f78a4c4dbb1cc28ceaeaa2ca11b1ab3c425a9b03d9e6",
            },
            Pinned {
                path: "amdgpu/navy_flounder_mec2.bin",
                sha256: "f615b304e42a1ffe30a3f78a4c4dbb1cc28ceaeaa2ca11b1ab3c425a9b03d9e6",
            },
            Pinned {
                path: "amdgpu/navy_flounder_pfp.bin",
                sha256: "549cb69a1e270bdb0355271f47b4e3f466fca6c64dd300ba3d4ae4dbb9036108",
            },
            Pinned {
                path: "amdgpu/navy_flounder_rlc.bin",
                sha256: "5a016db2f7c7a00b2e6d09d824dd6d2422d8df74a40a5fe0ee523804008e5284",
            },
            Pinned {
                path: "amdgpu/navy_flounder_sdma.bin",
                sha256: "232a6016e81e62559411de2fcd8532587da3474dd7b480fd8fc09e0db93f6b5d",
            },
            Pinned {
                path: "amdgpu/navy_flounder_smc.bin",
                sha256: "8c9642ce854447f6ec453b1679e34b6c961cd481eaf01f9295d25710b88bdc78",
            },
            Pinned {
                path: "amdgpu/navy_flounder_sos.bin",
                sha256: "bdb7342c92b218dc56ffcfb8cbc06d6f3e1e8eedfe7f4ae27393c42247f34751",
            },
            Pinned {
                path: "amdgpu/picasso_ce.bin",
                sha256: "7770a26a59c84048f109765410d64dbfdefc313a448a400b92fabcee3f4eff7a",
            },
            Pinned {
                path: "amdgpu/picasso_me.bin",
                sha256: "2e955e860ccbacbf2163c467da53410b186cebfc1cf30c41b3e6db5a76017a51",
            },
            Pinned {
                path: "amdgpu/picasso_mec.bin",
                sha256: "c51f958b8379d4890fc66251ab3a04ea0b24e8871f2f7b09ad7b41ea22f1d899",
            },
            Pinned {
                path: "amdgpu/picasso_mec2.bin",
                sha256: "c51f958b8379d4890fc66251ab3a04ea0b24e8871f2f7b09ad7b41ea22f1d899",
            },
            Pinned {
                path: "amdgpu/picasso_pfp.bin",
                sha256: "7e05268b13337c3aa1701126f9052f7fdd7dd7d9bb3166c2cee2abd85b9dc183",
            },
            Pinned {
                path: "amdgpu/picasso_rlc.bin",
                sha256: "fac145d69ea654c75d7c0e307cf0ae2ea2aabb5d68977b0b27da2c6fa0f3ae63",
            },
            Pinned {
                path: "amdgpu/picasso_sdma.bin",
                sha256: "c7f19468456f1054fb7858f9bce82ce7245c455fe7e049f9e9397989d104372d",
            },
            Pinned {
                path: "amdgpu/psp_13_0_0_sos.bin",
                sha256: "4a51299f6d0a15bbba9694419f7891e6accc01dbd2dd67c06add7bfd75a45ac6",
            },
            Pinned {
                path: "amdgpu/psp_13_0_10_sos.bin",
                sha256: "0bcaaad9cd8578d3841ae69155a6bd4fc3ceae8f4fb5a6ba4f576e7ace94d1d9",
            },
            Pinned {
                path: "amdgpu/psp_13_0_11_toc.bin",
                sha256: "11e3529d748e2b6b204681183360a6ead80665b8deda996dfcf35973f789fc3d",
            },
            Pinned {
                path: "amdgpu/psp_13_0_4_toc.bin",
                sha256: "11e3529d748e2b6b204681183360a6ead80665b8deda996dfcf35973f789fc3d",
            },
            Pinned {
                path: "amdgpu/psp_13_0_5_toc.bin",
                sha256: "2dfcc2b4d6b7f072a471da3852164560ae709bb563626997c41ef1ef17588bbe",
            },
            Pinned {
                path: "amdgpu/psp_13_0_7_sos.bin",
                sha256: "94db505fa6482f258c33a0a8d412050f6d843ab4ada368252e988f82f8a26fa8",
            },
            Pinned {
                path: "amdgpu/psp_13_0_8_toc.bin",
                sha256: "d1cde732906d11bca2b8d7df3c3d4bcb5696501f7e570ceab8504a79dc94962f",
            },
            Pinned {
                path: "amdgpu/psp_14_0_0_toc.bin",
                sha256: "da82e510ba90b3939656ecd2092870e5eef1c1b71ad2a4b776bc9e57bae1f05f",
            },
            Pinned {
                path: "amdgpu/psp_14_0_1_toc.bin",
                sha256: "c629a9996fbdd487bd08d7d163fc953e03d197faee56d0984b7ca9875de25cb0",
            },
            Pinned {
                path: "amdgpu/psp_14_0_2_sos.bin",
                sha256: "7b538448b57d4f9dd06b2eea90d4f86a16e65e3027cdecee8db71c2c5f1fa243",
            },
            Pinned {
                path: "amdgpu/psp_14_0_3_sos.bin",
                sha256: "28469a0857c813c54a0492423cdf0b0caf757428400036377e19c47e5af62478",
            },
            Pinned {
                path: "amdgpu/psp_14_0_4_toc.bin",
                sha256: "bbb69c7d83f4400abdd644a9f16238ed0d35d453a2fcf57796ae70e1cd258d7d",
            },
            Pinned {
                path: "amdgpu/raven2_ce.bin",
                sha256: "eb6f47850eccb751cb5f949c09550fc28b5ff8802c36d3b952a5a36c5d342098",
            },
            Pinned {
                path: "amdgpu/raven2_me.bin",
                sha256: "1d5f3b34fdd27735dce1b62b20dfceadd98eaeb94f95684c095cc2ab6d2b6864",
            },
            Pinned {
                path: "amdgpu/raven2_mec.bin",
                sha256: "d1e4d3a766e8e7a539431fdc84ad9b87cb51817a644bdc0c616ef782e62696c0",
            },
            Pinned {
                path: "amdgpu/raven2_mec2.bin",
                sha256: "d1e4d3a766e8e7a539431fdc84ad9b87cb51817a644bdc0c616ef782e62696c0",
            },
            Pinned {
                path: "amdgpu/raven2_pfp.bin",
                sha256: "29ec75eb4599bfd9a483d90c9b3deb7f1448d014974e387189a5e54f91a7ec28",
            },
            Pinned {
                path: "amdgpu/raven2_rlc.bin",
                sha256: "370b453daf80ae22b40451b98454a4a2c9d1dd3168a5ab664509a25493070e73",
            },
            Pinned {
                path: "amdgpu/raven2_sdma.bin",
                sha256: "d15abea9f0060f7d8771013176c69dfe6796bd2fa29b59a3fd7796cf12362187",
            },
            Pinned {
                path: "amdgpu/raven_ce.bin",
                sha256: "7770a26a59c84048f109765410d64dbfdefc313a448a400b92fabcee3f4eff7a",
            },
            Pinned {
                path: "amdgpu/raven_me.bin",
                sha256: "2e955e860ccbacbf2163c467da53410b186cebfc1cf30c41b3e6db5a76017a51",
            },
            Pinned {
                path: "amdgpu/raven_mec.bin",
                sha256: "c51f958b8379d4890fc66251ab3a04ea0b24e8871f2f7b09ad7b41ea22f1d899",
            },
            Pinned {
                path: "amdgpu/raven_mec2.bin",
                sha256: "c51f958b8379d4890fc66251ab3a04ea0b24e8871f2f7b09ad7b41ea22f1d899",
            },
            Pinned {
                path: "amdgpu/raven_pfp.bin",
                sha256: "7e05268b13337c3aa1701126f9052f7fdd7dd7d9bb3166c2cee2abd85b9dc183",
            },
            Pinned {
                path: "amdgpu/raven_rlc.bin",
                sha256: "4bd15ce9e27af4e0e6bcfac44ba3b219816073f88990469b5f807d8e33bd1479",
            },
            Pinned {
                path: "amdgpu/raven_sdma.bin",
                sha256: "c7f19468456f1054fb7858f9bce82ce7245c455fe7e049f9e9397989d104372d",
            },
            Pinned {
                path: "amdgpu/renoir_ce.bin",
                sha256: "d98bbdfb47fc6134622ebc1f69ae0494dd3c1a5119a0b63d22f0c01bfe60b78e",
            },
            Pinned {
                path: "amdgpu/renoir_dmcub.bin",
                sha256: "1c9d74c58dd14dacd6d4a330dcf9820b2263d6a7d39fa54c826636a797b4b6a8",
            },
            Pinned {
                path: "amdgpu/renoir_me.bin",
                sha256: "f066821b6703dd3bbc203db7440978e274cd985da2f6b42980ddc41a7ebb0233",
            },
            Pinned {
                path: "amdgpu/renoir_mec.bin",
                sha256: "0e4c6712f75af494c3fd70386bc07739cab3aafd77c4fe8efb46c0bc1ae4eba6",
            },
            Pinned {
                path: "amdgpu/renoir_mec2.bin",
                sha256: "0e4c6712f75af494c3fd70386bc07739cab3aafd77c4fe8efb46c0bc1ae4eba6",
            },
            Pinned {
                path: "amdgpu/renoir_pfp.bin",
                sha256: "6551ea996a298fb9dd2072cdaa140187ee8e0b9f220bbd691fbe23c094a87539",
            },
            Pinned {
                path: "amdgpu/renoir_rlc.bin",
                sha256: "66f4397c2e9d19af245f9da290c8678eb1a51cc815fa7864a9383c2cd0db319d",
            },
            Pinned {
                path: "amdgpu/renoir_sdma.bin",
                sha256: "cba8658ea950a99115ca46ee88c9622240632a0ca1731abbcd18b6d9be9e09de",
            },
            Pinned {
                path: "amdgpu/sdma_5_2_6.bin",
                sha256: "3a163db00eb7e4752be8adbd61cf7dd8f08d924e59a6f798ced7dfcd89f340ed",
            },
            Pinned {
                path: "amdgpu/sdma_5_2_7.bin",
                sha256: "16fe80dc866b323e15a06f51646ef0f036878ad34da66921fcdb8167207d6b2b",
            },
            Pinned {
                path: "amdgpu/sdma_6_0_0.bin",
                sha256: "82cd01a24171af12de6c7ac4ee7471aa2dfcf51f9677e7bae9cd4c75e07761ee",
            },
            Pinned {
                path: "amdgpu/sdma_6_0_1.bin",
                sha256: "708c2c2c45262c98ebe8e34e32c3f1ce8eb5b007bab560c9ea9b576a8e4d6768",
            },
            Pinned {
                path: "amdgpu/sdma_6_0_2.bin",
                sha256: "16c374344d2894da751f7028f9ec1f7520035fa9548d8c750d99a00a4afa86c7",
            },
            Pinned {
                path: "amdgpu/sdma_6_0_3.bin",
                sha256: "d47ac4db523aa35d77b27d57c35d4c04f431229dec6c0d667c36d98b985a6933",
            },
            Pinned {
                path: "amdgpu/sdma_6_1_0.bin",
                sha256: "85f9f3714de68eee74cdf4852d709bc36a5c73a00e943b707bc2ce10d6b7bab4",
            },
            Pinned {
                path: "amdgpu/sdma_6_1_1.bin",
                sha256: "e7b7a23923ab691665e6ad16bbc8431a92f7c049da4b0b19a82c45fba03d4979",
            },
            Pinned {
                path: "amdgpu/sdma_6_1_2.bin",
                sha256: "5947d78eb308a3f6a62d772c5a6493b21439c73eac139f9c22f080f660b4f4f3",
            },
            Pinned {
                path: "amdgpu/sdma_6_1_3.bin",
                sha256: "8c651f32cbf030b6239ecc44f01bc9f5d5a193f333e21f2103736aff33227361",
            },
            Pinned {
                path: "amdgpu/sdma_7_0_0.bin",
                sha256: "beaafb53993a106edd392392d5896245ae2a957c6d0f495d0002eec72ad8ad38",
            },
            Pinned {
                path: "amdgpu/sdma_7_0_1.bin",
                sha256: "73c29e1c1714ebc95d2221ba56e187910902891593010653bf9518937e414a59",
            },
            Pinned {
                path: "amdgpu/sienna_cichlid_ce.bin",
                sha256: "156769265ed26c8cb14902a13e14871732245daeffb793bdf394c1bd3de76f00",
            },
            Pinned {
                path: "amdgpu/sienna_cichlid_dmcub.bin",
                sha256: "286458c7911172734dd514631dcfba9690c2242f24f9be72afd6b56c0341974a",
            },
            Pinned {
                path: "amdgpu/sienna_cichlid_me.bin",
                sha256: "fbdf0e27e1c232e5b0a69f52efd5692a1803ec2a0d77201ea678dc8bc6407116",
            },
            Pinned {
                path: "amdgpu/sienna_cichlid_mec.bin",
                sha256: "ce7442ce45828e5726bb7b05d1fba7f228dd184f5c0a9daf6647a025540d7d39",
            },
            Pinned {
                path: "amdgpu/sienna_cichlid_mec2.bin",
                sha256: "ce7442ce45828e5726bb7b05d1fba7f228dd184f5c0a9daf6647a025540d7d39",
            },
            Pinned {
                path: "amdgpu/sienna_cichlid_pfp.bin",
                sha256: "fa904ab1609ab090d90edc0d11132fc9821a05800466b04a193c62d5a5c2d5ae",
            },
            Pinned {
                path: "amdgpu/sienna_cichlid_rlc.bin",
                sha256: "19d19bce396b6dc725acb87cdf419e6151a1b2961ff43d6e026e17ecf20c83d0",
            },
            Pinned {
                path: "amdgpu/sienna_cichlid_sdma.bin",
                sha256: "1aad9d95e1205d4a0c8da01670aa9fc6f77010ac04a321d8c644f581ada6c7ce",
            },
            Pinned {
                path: "amdgpu/sienna_cichlid_smc.bin",
                sha256: "0eb99764288f764fd853d6973693ffa52419cc7ba62074aee85df4a3e8d0286d",
            },
            Pinned {
                path: "amdgpu/sienna_cichlid_sos.bin",
                sha256: "67706b9e1545bf68850bf9cea97660af5972574ecb0ca30041174efbb59fac37",
            },
            Pinned {
                path: "amdgpu/smu_13_0_0.bin",
                sha256: "3551e1ef1f0cf542d1a728bdff123142e7cf86b550974d229668b01804c3992d",
            },
            Pinned {
                path: "amdgpu/smu_13_0_10.bin",
                sha256: "d1c59c86d7d2b021218fa6a5c24a64057d39a86e115c8be4b99938499baae28e",
            },
            Pinned {
                path: "amdgpu/smu_13_0_7.bin",
                sha256: "6046f6379f42b4d3618151eace413d8c076ea374944afb770a8871ad79fcec55",
            },
            Pinned {
                path: "amdgpu/smu_14_0_2.bin",
                sha256: "1b2054e3f710d1ab8dbdf6ff35914ad376b51caa6337831260c955add874b2ee",
            },
            Pinned {
                path: "amdgpu/smu_14_0_3.bin",
                sha256: "7624724231b0986b59f59705e7c854c482193f6b3b591ebdda58cb62af81c010",
            },
            Pinned {
                path: "amdgpu/vangogh_ce.bin",
                sha256: "de39ff5c1f45a4a3d2b7e0760a2ff64a593e5f3e03e82600c62e18bc72f48e01",
            },
            Pinned {
                path: "amdgpu/vangogh_dmcub.bin",
                sha256: "3a0d453670c4312bb5ef8ddf0cfe9842ce08d0546be3d3846aad1a6013b3252a",
            },
            Pinned {
                path: "amdgpu/vangogh_me.bin",
                sha256: "922444d873abfe592af8f3ea0faa61a053ce94269ad3dd19dbd72cb5a96eceeb",
            },
            Pinned {
                path: "amdgpu/vangogh_mec.bin",
                sha256: "48ac7448a86f75dac168c19c0f4e10734cc2c5fa9fc7cb28aacfad5c59527170",
            },
            Pinned {
                path: "amdgpu/vangogh_mec2.bin",
                sha256: "48ac7448a86f75dac168c19c0f4e10734cc2c5fa9fc7cb28aacfad5c59527170",
            },
            Pinned {
                path: "amdgpu/vangogh_pfp.bin",
                sha256: "425359a89c32fa4b9ae7ce487f23a76e51c9003882185c30d7b167bbeefdc6ba",
            },
            Pinned {
                path: "amdgpu/vangogh_rlc.bin",
                sha256: "a3512355132203d8aca122e246b3fa8dcf5aa13c064011e8ffedf5674656b58b",
            },
            Pinned {
                path: "amdgpu/vangogh_sdma.bin",
                sha256: "7e81b24cb357e3373bf0d7b94bff53c8b0225fd87d07d6940d98241d9ec572fd",
            },
            Pinned {
                path: "amdgpu/vangogh_toc.bin",
                sha256: "2ca90c91f7e1756d5c1bd5443007768c692fbe14a228eb5a87e47953c62f5d75",
            },
            Pinned {
                path: "amdgpu/vega10_ce.bin",
                sha256: "6bb4c122368678975fa1108c44e7e6e643311fb332165bbde2743c76f888baea",
            },
            Pinned {
                path: "amdgpu/vega10_me.bin",
                sha256: "fdfc713030594d008dd861c1014a6fe87d02aeea24a37d016295de920f2cde6c",
            },
            Pinned {
                path: "amdgpu/vega10_mec.bin",
                sha256: "f5f32cd54001b824326f739f44a57875186d0481b5aa19970b87cc4fdc3bb7fb",
            },
            Pinned {
                path: "amdgpu/vega10_mec2.bin",
                sha256: "f5f32cd54001b824326f739f44a57875186d0481b5aa19970b87cc4fdc3bb7fb",
            },
            Pinned {
                path: "amdgpu/vega10_pfp.bin",
                sha256: "bf8bf9e34e5b15b6d2378315b291d7f8227ec7c610004e72a5fc19724f0b1499",
            },
            Pinned {
                path: "amdgpu/vega10_rlc.bin",
                sha256: "6b58ded2b3bdea5601dcb88e9b102a62ef2b29b5535d5bf6e0a56e30083fca48",
            },
            Pinned {
                path: "amdgpu/vega10_sdma.bin",
                sha256: "c5e748cfbba6a655295d500880f11df435c8d4cb8db8f077a98579beadd4a13b",
            },
            Pinned {
                path: "amdgpu/vega10_sdma1.bin",
                sha256: "1f7977027eff7c71ccb198341f7b94b1efa592dc6e8afd0f67ba4744dc7e118f",
            },
            Pinned {
                path: "amdgpu/vega10_sos.bin",
                sha256: "083a03f42eb5098d5a7b9037bbd0c9f177fd555035cdc073089f59c7eb4f8ca5",
            },
            Pinned {
                path: "amdgpu/vega12_ce.bin",
                sha256: "ce02ea459f3e4c7767ed0c57df05c254210e923a38f205a2ea55dd26dad3f6c3",
            },
            Pinned {
                path: "amdgpu/vega12_me.bin",
                sha256: "d95737a20998d429f893b15d80de62aa114fe6825aae60a00afca2838bdf09a6",
            },
            Pinned {
                path: "amdgpu/vega12_mec.bin",
                sha256: "4b9da907b0e9a1788061ef7f96934de875a107a73c999bf83f70ca6d4b3351f4",
            },
            Pinned {
                path: "amdgpu/vega12_mec2.bin",
                sha256: "4b9da907b0e9a1788061ef7f96934de875a107a73c999bf83f70ca6d4b3351f4",
            },
            Pinned {
                path: "amdgpu/vega12_pfp.bin",
                sha256: "0af775b72758e07fbcc498241326d7475c4932ccff3eec7d1a90901c41b14221",
            },
            Pinned {
                path: "amdgpu/vega12_rlc.bin",
                sha256: "a6f7fc4b038d78cc7ec82f474c91330c6180cf2813f0608ed37c8ab50ad1557c",
            },
            Pinned {
                path: "amdgpu/vega12_sdma.bin",
                sha256: "d87f1befbfe685dec382a4a426171969306252971466c7dca695aaeb70d99c68",
            },
            Pinned {
                path: "amdgpu/vega12_sdma1.bin",
                sha256: "3bec6a0ddf2fd986ea52593b62e2940fad94e52564ce60af9374d4e562f766d7",
            },
            Pinned {
                path: "amdgpu/vega12_sos.bin",
                sha256: "54064ac7997437541f85781103077f291db60a57f481c25df4a6e62103fbf008",
            },
            Pinned {
                path: "amdgpu/vega20_ce.bin",
                sha256: "aa168fc7d3d99c323fd445674eb0227bb5fa0072d95e3e95e9e16e3b3ba55c0f",
            },
            Pinned {
                path: "amdgpu/vega20_me.bin",
                sha256: "a5889a7bb174437d11125565132de58e00a5ddf0b84104df96ed3930e5fd1c3c",
            },
            Pinned {
                path: "amdgpu/vega20_mec.bin",
                sha256: "7275323c00200905f6c1efaadb7d18d5e9f76f0a3edfa06cc86fc8b2bb2e904e",
            },
            Pinned {
                path: "amdgpu/vega20_mec2.bin",
                sha256: "7275323c00200905f6c1efaadb7d18d5e9f76f0a3edfa06cc86fc8b2bb2e904e",
            },
            Pinned {
                path: "amdgpu/vega20_pfp.bin",
                sha256: "37bfd1994b757ff3cef7edb81d0ab969831f689d0cfcf3e9f2f63d7bf148f197",
            },
            Pinned {
                path: "amdgpu/vega20_rlc.bin",
                sha256: "786416def28a7a2f2db4abd5cecae5d4694fe1368f011ce2b26e100f9f008a4a",
            },
            Pinned {
                path: "amdgpu/vega20_sdma.bin",
                sha256: "1457d02c5c7bc0d69b7aa456867cd99d73789441b34ff2c6c982a87d9d600875",
            },
            Pinned {
                path: "amdgpu/vega20_sdma1.bin",
                sha256: "d61b687e9f3bcd930b236f2922ff352de3209c99e026403be6c9a59f2add1b90",
            },
            Pinned {
                path: "amdgpu/vega20_sos.bin",
                sha256: "0b162ed3731537b410f3bb48fa89a0111752644abcd72e5c8ff6112c83b4a193",
            },
            Pinned {
                path: "amdgpu/yellow_carp_ce.bin",
                sha256: "bd1fd7a357d7c9aa489469166435aa2d3e2ee1b324d4be35e9a648c794281674",
            },
            Pinned {
                path: "amdgpu/yellow_carp_dmcub.bin",
                sha256: "8d546bbbdcec355625dfb4bb4baef78841793c9c0209be42df5305855094f4eb",
            },
            Pinned {
                path: "amdgpu/yellow_carp_me.bin",
                sha256: "e2eeb8958a08231813943dabffd0e18ab65e7c0338a36155b9e6584ce55df31f",
            },
            Pinned {
                path: "amdgpu/yellow_carp_mec.bin",
                sha256: "9020014a34a9357b28058f4ecdf1f0d3ffbcac7265df04c544722ed5f7447e9b",
            },
            Pinned {
                path: "amdgpu/yellow_carp_mec2.bin",
                sha256: "9020014a34a9357b28058f4ecdf1f0d3ffbcac7265df04c544722ed5f7447e9b",
            },
            Pinned {
                path: "amdgpu/yellow_carp_pfp.bin",
                sha256: "b817f15a37ae080d5037a159732d60be24dda0bed74b6a3ba609d7c38f4d29a7",
            },
            Pinned {
                path: "amdgpu/yellow_carp_rlc.bin",
                sha256: "bf41c78ecf4f3444ee14c917358485e55bfc5c496779821f1cad643b25a3da7f",
            },
            Pinned {
                path: "amdgpu/yellow_carp_sdma.bin",
                sha256: "be8cdc90616c6aa1e92cf1307e18515958a5c6b80552e20fa4452e2e61c18fd4",
            },
            Pinned {
                path: "amdgpu/yellow_carp_toc.bin",
                sha256: "9fc8da2f6106bf657222ca4bcca687e66e657e5710278c694d9d0e862221758d",
            },
        ],
        licences: &[Pinned {
            path: "LICENSES/LICENSE.amdgpu",
            sha256: "572872598565dc3513470de971a32bf9db301f47afeef3636345eadae33b2eee",
        }],
    },
];

/// The firmware component named `name`.
pub fn find(name: &str) -> Option<&'static FirmwareComponent> {
    COMPONENTS.iter().find(|component| component.name == name)
}

/// The firmware components machines of `arch` may need.
pub fn for_arch(arch: &str) -> impl Iterator<Item = &'static FirmwareComponent> + '_ {
    COMPONENTS
        .iter()
        .filter(move |component| component.arches.contains(&arch))
}

/// Where linux-firmware publishes `file` of the pinned release.
pub fn upstream_url(file: &Pinned) -> String {
    let mut url = String::from(UPSTREAM);
    url.push_str(LINUX_FIRMWARE_TAG);
    url.push('/');
    url.push_str(file.path);
    url
}

/// The folder `component` owns, below `/`: `usr/lib/firmware/i915`.
pub fn folder_path(component: &FirmwareComponent) -> String {
    let mut path = String::from(FIRMWARE_FOLDER);
    path.push('/');
    path.push_str(component.folder);
    path
}

fn in_folder(component: &FirmwareComponent, name: &str) -> String {
    let mut path = folder_path(component);
    path.push('/');
    path.push_str(name);
    path
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The hex of `digest`.
pub fn hex(digest: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(digest.len() * 2);
    for byte in digest {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 0xf)]));
    }
    text
}

/// Whether `bytes` are the pinned `file`.
pub fn matches_pin(file: &Pinned, bytes: &[u8]) -> bool {
    hex(&index::sha256(bytes)) == file.sha256
}

/// The entries of `whence` (linux-firmware's `WHENCE`) for `files`: of each driver's block that
/// lists one of them, its header, its licence lines and notes, and the paragraphs of those files,
/// leaving out the paragraphs of the driver's other files.
pub fn whence_entries(whence: &str, files: &[Pinned]) -> String {
    let mut excerpt = String::new();
    for block in blocks(whence) {
        let paragraphs: Vec<&str> = block
            .split("\n\n")
            .map(|paragraph| paragraph.trim_matches('\n'))
            .collect();
        let ours = |paragraph: &str| {
            paragraph
                .lines()
                .next()
                .and_then(|line| line.strip_prefix("File:"))
                .map(str::trim)
                .is_some_and(|listed| files.iter().any(|file| file.path == listed))
        };
        if !paragraphs.iter().any(|paragraph| ours(paragraph)) {
            continue;
        }
        for paragraph in paragraphs {
            if !paragraph.is_empty() && (!paragraph.starts_with("File:") || ours(paragraph)) {
                excerpt.push_str(paragraph);
                excerpt.push_str("\n\n");
            }
        }
        excerpt.push_str(SEPARATOR);
        excerpt.push_str("\n\n");
    }
    excerpt
}

const SEPARATOR: &str =
    "--------------------------------------------------------------------------";

fn is_separator(line: &str) -> bool {
    line.len() >= 60 && line.bytes().all(|byte| byte == b'-')
}

fn blocks(whence: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut block = String::new();
    for line in whence.lines() {
        if is_separator(line) {
            blocks.push(core::mem::take(&mut block));
        } else {
            block.push_str(line);
            block.push('\n');
        }
    }
    blocks.push(block);
    blocks
}

/// Why a firmware component's files could not be gathered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gathering {
    /// The file could not be fetched.
    Unreachable(&'static str),
    /// The file fetched is not the pinned one.
    NotPinned(&'static str),
}

/// `component`'s files below `/` with their bytes: its firmware, its licence texts and its
/// `WHENCE` entries, all in its folder. `fetch` gets a file of the pinned release; every file is
/// checked against its pin.
pub fn gather(
    component: &FirmwareComponent,
    fetch: &mut dyn FnMut(&Pinned) -> Option<Vec<u8>>,
) -> Result<Vec<(String, Vec<u8>)>, Gathering> {
    let mut fetch_pinned = |file: &Pinned| -> Result<Vec<u8>, Gathering> {
        let bytes = fetch(file).ok_or(Gathering::Unreachable(file.path))?;
        match matches_pin(file, &bytes) {
            true => Ok(bytes),
            false => Err(Gathering::NotPinned(file.path)),
        }
    };
    let mut gathered = Vec::new();
    for file in component.files {
        let path = in_folder(component, &file.path[component.folder.len() + 1..]);
        gathered.push((path, fetch_pinned(file)?));
    }
    for licence in component.licences {
        gathered.push((
            in_folder(component, base_name(licence.path)),
            fetch_pinned(licence)?,
        ));
    }
    let whence = fetch_pinned(&WHENCE)?;
    let excerpt = whence_entries(&String::from_utf8_lossy(&whence), component.files);
    gathered.push((in_folder(component, WHENCE_EXCERPT), excerpt.into_bytes()));
    Ok(gathered)
}

/// `component`'s record for a store, its files at offset 0 until [`index::store_image`] places
/// them.
pub fn record(component: &FirmwareComponent, gathered: &[(String, Vec<u8>)]) -> Component {
    Component {
        name: component.name.into(),
        title: component.title.into(),
        summary: component.summary.into(),
        on_remove: component.on_remove.into(),
        needs: Vec::new(),
        files: gathered
            .iter()
            .map(|(path, bytes)| File {
                path: path.clone(),
                mode: 0o644,
                offset: 0,
                length: bytes.len() as u64,
                sha256: index::sha256(bytes),
            })
            .collect(),
    }
}
