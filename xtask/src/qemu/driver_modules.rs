//! The driver module boot test (#192, #221), on x86_64: the release kernel, which builds no
//! Ethernet driver in, booted with an emulated Intel e1000 and QEMU's user networking. The
//! `ethernet` module is loaded on demand and its adapter gets 10.0.2.15 by DHCP:
//! `/proc/driver/modules` says `loaded`, `ip addr` shows the lease and `device list` names the
//! module in the driver column. Booted again with only the architecture's virtio adapter, no
//! module is loaded.

use super::*;

const MODULES_TIMEOUT: Duration = Duration::from_secs(120);
const COMMANDS: [&str; 2] = [
    "sleep 5; cat /proc/driver/modules; ip addr; device list; echo EGGOS-MODULES $?\r",
    "exit\r",
];
const LOADED: &str = "ethernet\tloaded\t";
const WANTED_WITH_E1000: [&str; 4] = [
    LOADED,
    "10.0.2.15",
    "(module ethernet)",
    "EGGOS-MODULES 0",
];
const NETWORK_ID: &str = "modules0";

fn e1000_args() -> Vec<String> {
    vec![
        "-netdev".into(),
        format!("user,id={NETWORK_ID}"),
        "-device".into(),
        format!("e1000,netdev={NETWORK_ID}"),
    ]
}

fn boot(arch: &Arch, kernel: &Path, adapter: &[String]) -> Result<String, String> {
    let mut child = Command::new(arch.qemu)
        .args(interactive_args(arch, false))
        .args(adapter)
        .arg("-kernel")
        .arg(kernel)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start {}: {e} (is QEMU installed?)", arch.qemu))?;
    let output = echo_console_to_stderr(child.stdout.take().expect("stdout is piped"));
    let mut keyboard = child.stdin.take().expect("stdin is piped");
    let started = Instant::now();
    let mut console = Vec::new();
    let mut typed = 0;
    let status = loop {
        console.extend(output.try_iter().flatten());
        let prompts = String::from_utf8_lossy(&console)
            .matches(SHELL_PROMPT)
            .count();
        if typed < COMMANDS.len() && prompts > typed {
            keyboard
                .write_all(COMMANDS[typed].as_bytes())
                .and_then(|()| keyboard.flush())
                .map_err(|e| format!("{}: could not type on the console: {e}", arch.name))?;
            typed += 1;
        }
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        if started.elapsed() > MODULES_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "{}: the driver module boot test did not power off within {}s",
                arch.name,
                MODULES_TIMEOUT.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    console.extend(output.iter().flatten());
    if !status.success() {
        return Err(format!("{}: QEMU did not exit cleanly after `exit`", arch.name));
    }
    Ok(String::from_utf8_lossy(&console).into_owned())
}

fn verdict(arch: &str, with_e1000: &str, virtio_only: &str) -> Result<(), String> {
    for wanted in WANTED_WITH_E1000 {
        if !with_e1000.contains(wanted) {
            return Err(format!(
                "{arch}: booted with an e1000, the console has no `{wanted}`"
            ));
        }
    }
    if virtio_only.contains("\tloaded\t") {
        return Err(format!(
            "{arch}: booted with a virtio adapter only, a driver module was loaded"
        ));
    }
    Ok(())
}

/// Runs the driver module boot test (see the module documentation) on `kernel`, the release
/// kernel for `arch`; nothing on architectures other than x86_64.
pub fn check(arch: &Arch, kernel: &Path) -> Result<(), String> {
    if arch.name != "x86_64" {
        return Ok(());
    }
    eprintln!("xtask: booting {} in {} (driver modules)", arch.name, arch.qemu);
    let with_e1000 = boot(arch, kernel, &e1000_args())?;
    let virtio_only = boot(arch, kernel, &network_args(arch))?;
    verdict(arch.name, &with_e1000, &virtio_only)?;
    eprintln!("xtask: {}: driver module boot test passed", arch.name);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_e1000_boot_must_load_the_module_and_the_virtio_boot_none() {
        let loaded = "ethernet\tloaded\t-\t131072\ninet 10.0.2.15/24\n\
                      Network e1000 (module ethernet)\nEGGOS-MODULES 0\n";
        let idle = "ethernet\tidle\t-\t131072\n";
        assert!(verdict("x86_64", loaded, idle).is_ok());
        assert!(verdict("x86_64", idle, idle).is_err());
        assert!(verdict("x86_64", loaded, loaded).is_err());
    }
}
