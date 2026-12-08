//! Driver modules (#192): each module crate is built for the kernel's target as a static
//! library (position-independent, its own copies of what it needs from `core`, `alloc` and the
//! drivers crate), then partially linked with the toolchain's `rust-lld` into one relocatable
//! object holding what its entry reaches. Each object's SHA-256, its layout (planned as the
//! kernel will plan it) and the devices it takes go into the module index the kernel is built
//! with (`EGGOS_MODULE_INDEX`). Test kernels carry the objects in their initramfs at
//! `/usr/lib/eggos/modules`; the release image carries them on its boot partition as
//! `EGGOS/MODULES.CPIO` ([`boot_archive`]), which the loader hands the kernel, so the release
//! kernel does not grow with them.

use crate::{Arch, sha256};
use eggos_drivers::module::image;
use eggos_drivers::module::index::{self, ModuleMatch, ModuleRecord};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Where the image keeps the module objects, as the kernel reads them.
pub const FOLDER: &str = "usr/lib/eggos/modules";

const ENTRY: &str = "eggos_module_entry";
const RUSTFLAGS: &str = "-C relocation-model=pic";

/// A module: its name, its crate, and the devices its drivers take.
struct Module {
    name: &'static str,
    package: &'static str,
    matches: &'static [ModuleMatch<'static>],
}

const MODULES: &[Module] = &[
    Module {
        name: "ethernet",
        package: "eggos-module-ethernet",
        matches: eggos_drivers::ethernet::adapter::MODULE_MATCHES,
    },
    Module {
        name: "hd-audio",
        package: "eggos-module-hd-audio",
        matches: eggos_drivers::sound::hda::MODULE_MATCHES,
    },
    Module {
        name: "amd-display",
        package: "eggos-module-amd-display",
        matches: eggos_drivers::gpu::amd_dcn::MODULE_MATCHES,
    },
    Module {
        name: "apple-display",
        package: "eggos-module-apple-display",
        matches: eggos_drivers::apple::DISPLAY_MODULE_MATCHES,
    },
    Module {
        name: "i2c-hid",
        package: "eggos-module-i2c-hid",
        matches: eggos_drivers::input::i2c_hid::MODULE_MATCHES,
    },
    Module {
        name: "intel-display",
        package: "eggos-module-intel-display",
        matches: eggos_drivers::gpu::intel::MODULE_MATCHES,
    },
    Module {
        name: "intel-wifi",
        package: "eggos-module-intel-wifi",
        matches: eggos_drivers::wifi::iwx::devices::MODULE_MATCHES,
    },
    Module {
        name: "nvidia-display",
        package: "eggos-module-nvidia-display",
        matches: eggos_drivers::gpu::nvidia_gsp::MODULE_MATCHES,
    },
    Module {
        name: "soc-display",
        package: "eggos-module-soc-display",
        matches: eggos_drivers::gpu::SOC_DISPLAY_MODULE_MATCHES,
    },
];

/// What [`build`] made: the index, and each object with its path in the image.
#[derive(Debug)]
pub struct Built {
    pub index: PathBuf,
    pub objects: Vec<(String, PathBuf)>,
}

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask sits in the workspace")
        .to_path_buf()
}

fn target_folder() -> PathBuf {
    workspace().join("target").join("modules")
}

fn rust_lld() -> Result<PathBuf, String> {
    let output = Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .map_err(|e| format!("rustc --print sysroot: {e}"))?;
    let sysroot = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let version = Command::new("rustc")
        .arg("-vV")
        .output()
        .map_err(|e| format!("rustc -vV: {e}"))?;
    let text = String::from_utf8_lossy(&version.stdout).to_string();
    let host = text
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .ok_or("rustc -vV names no host")?;
    let lld = Path::new(&sysroot)
        .join("lib")
        .join("rustlib")
        .join(host)
        .join("bin")
        .join(if cfg!(windows) { "rust-lld.exe" } else { "rust-lld" });
    lld.exists()
        .then_some(lld)
        .ok_or_else(|| "the toolchain has no rust-lld".to_string())
}

fn library_name(package: &str) -> String {
    format!("lib{}.a", package.replace('-', "_"))
}

fn build_library(arch: &Arch, module: &Module) -> Result<PathBuf, String> {
    let status = Command::new(env!("CARGO"))
        .current_dir(workspace())
        .args([
            "build",
            "--release",
            "-p",
            module.package,
            "--target",
            arch.target,
            "--target-dir",
        ])
        .arg(target_folder())
        .env("RUSTFLAGS", RUSTFLAGS)
        .status()
        .map_err(|e| format!("cargo build -p {}: {e}", module.package))?;
    if !status.success() {
        return Err(format!("the {} module did not build", module.name));
    }
    let triple = Path::new(arch.target)
        .file_stem()
        .map_or(arch.target.to_string(), |stem| stem.to_string_lossy().to_string());
    Ok(target_folder()
        .join(triple)
        .join("release")
        .join(library_name(module.package)))
}

fn partial_link(library: &Path, object: &Path) -> Result<(), String> {
    let status = Command::new(rust_lld()?)
        .args(["-flavor", "gnu", "-r", "-u", ENTRY, "-o"])
        .arg(object)
        .arg(library)
        .status()
        .map_err(|e| format!("rust-lld -r: {e}"))?;
    match status.success() {
        true => Ok(()),
        false => Err(format!("{}: the partial link failed", library.display())),
    }
}

/// Builds every module for `arch`, and the index naming them.
pub fn build(arch: &Arch) -> Result<Built, String> {
    let folder = target_folder().join(arch.name);
    std::fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let mut objects = Vec::new();
    let mut laid_out = Vec::new();
    for module in MODULES {
        let library = build_library(arch, module)?;
        let object = folder.join(format!("{}.o", module.name));
        partial_link(&library, &object)?;
        let data = std::fs::read(&object).map_err(|e| format!("{}: {e}", object.display()))?;
        let plan = image::plan(&data)
            .map_err(|error| format!("the {} module cannot be laid out: {error:?}", module.name))?;
        laid_out.push((
            module,
            sha256::digest(&data),
            plan.total_bytes as u32,
            plan.executed_bytes as u32,
        ));
        objects.push((format!("{FOLDER}/{}.o", module.name), object));
    }
    let records: Vec<ModuleRecord<'_>> = laid_out
        .iter()
        .map(|&(module, hash, layout_bytes, executed_bytes)| ModuleRecord {
            name: module.name,
            hash,
            layout_bytes,
            executed_bytes,
            matches: module.matches.to_vec(),
        })
        .collect();
    let index_path = folder.join("module-index.bin");
    std::fs::write(&index_path, index::encode(&records))
        .map_err(|e| format!("{}: {e}", index_path.display()))?;
    Ok(Built {
        index: index_path,
        objects,
    })
}

/// Whether the kernel links driver modules on `arch`: those whose relocations its linker applies.
pub fn runs_on(arch: &str) -> bool {
    matches!(arch, "x86_64" | "aarch64" | "riscv64")
}

/// The `MODULES.CPIO` a boot partition carries: every module's object for `arch`, as `<name>.o`.
pub fn boot_archive(arch: &Arch) -> Result<Vec<u8>, String> {
    let built = build(arch)?;
    let mut members = Vec::new();
    for (path, object) in &built.objects {
        let name = path.rsplit('/').next().unwrap_or(path);
        let data = std::fs::read(object).map_err(|e| format!("{}: {e}", object.display()))?;
        members.push(crate::initramfs::Member::file(name, data));
    }
    Ok(crate::initramfs::archive(&members, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_libraries_are_named_as_cargo_names_static_libraries() {
        assert_eq!(
            library_name("eggos-module-ethernet"),
            "libeggos_module_ethernet.a"
        );
        assert!(MODULES.iter().all(|module| !module.matches.is_empty()));
    }
}
