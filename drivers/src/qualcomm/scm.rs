//! Qualcomm's secure channel manager (#230): calls into TrustZone through `smc`, in the Arm
//! SMC calling convention with Qualcomm's argument word, and the peripheral authentication
//! service (PAS) that checks a coprocessor's signed firmware and lets it out of reset. A call
//! TrustZone interrupts is resumed with the session it handed back; one it put to sleep on a
//! wait queue is resumed once woken; a busy TrustZone is asked again a little later.

const STANDARD_CALL_64: u64 = 1 << 30;
const OWNER_SIP: u64 = 2;
const OWNER_SHIFT: u32 = 24;
const SERVICE_SHIFT: u32 = 8;
const INTERRUPTED: u64 = 1;
const WAITQ_SLEEP: u64 = 2;
const BUSY: i64 = -12;
const BUSY_RETRIES: u32 = 20;
const BUSY_PAUSE_MS: u32 = 30;
const WAITQ_PAUSE_MS: u32 = 1;
const SESSION_REGISTER: usize = 6;
const ARGUMENT_REGISTERS: usize = 4;
const VALUE: u64 = 0;
const READ_WRITE: u64 = 2;

const SERVICE_PIL: u64 = 0x02;
const PAS_INIT_IMAGE: u64 = 0x01;
const PAS_MEM_SETUP: u64 = 0x02;
const PAS_AUTH_AND_RESET: u64 = 0x05;
const PAS_SHUTDOWN: u64 = 0x06;
const PAS_IS_SUPPORTED: u64 = 0x07;
const SERVICE_INFO: u64 = 0x06;
const INFO_IS_CALL_AVAILABLE: u64 = 0x01;
const SERVICE_WAITQ: u64 = 0x24;
const WAITQ_RESUME: u64 = 0x02;

/// The `smc` instruction and a way to wait, as the kernel gives them.
pub trait SecureMonitor {
    /// Issues `smc #0` with `registers` in x0 to x7 and returns x0 to x7 after it.
    fn call(&mut self, registers: [u64; 8]) -> [u64; 8];
    /// Waits `milliseconds`.
    fn pause(&mut self, milliseconds: u32);
}

/// Why a call failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScmError {
    /// TrustZone refused the call: its status word.
    Refused(i64),
    /// The service answered with a failure: its result word.
    Failed(u64),
    /// The call takes more arguments than fit in registers.
    TooManyArguments,
}

/// The function identifier of `service`'s `command`, a standard 64-bit call to the SiP.
pub fn function_id(service: u64, command: u64) -> u64 {
    STANDARD_CALL_64 | (OWNER_SIP << OWNER_SHIFT) | (service << SERVICE_SHIFT) | command
}

/// The argument word: how many arguments, then two bits each saying whether one is a value or
/// a buffer the secure world reads and writes.
pub fn argument_info(kinds: &[u64]) -> u64 {
    kinds
        .iter()
        .enumerate()
        .fold(kinds.len() as u64, |info, (index, &kind)| {
            info | (kind << (4 + 2 * index))
        })
}

/// The channel to TrustZone.
pub struct Scm<M: SecureMonitor> {
    monitor: M,
}

impl<M: SecureMonitor> Scm<M> {
    /// The channel over `monitor`.
    pub fn new(monitor: M) -> Self {
        Self { monitor }
    }

    fn issue(&mut self, mut registers: [u64; 8]) -> [u64; 8] {
        loop {
            let answer = self.monitor.call(registers);
            match answer[0] {
                INTERRUPTED => {
                    registers[0] = INTERRUPTED;
                    registers[SESSION_REGISTER] = answer[SESSION_REGISTER];
                }
                WAITQ_SLEEP => {
                    self.monitor.pause(WAITQ_PAUSE_MS);
                    registers = [0; 8];
                    registers[0] = function_id(SERVICE_WAITQ, WAITQ_RESUME);
                    registers[1] = argument_info(&[VALUE]);
                    registers[2] = answer[2];
                }
                _ => return answer,
            }
        }
    }

    /// Calls `service`'s `command` with `arguments` of `kinds`: the result words on success.
    pub fn call(
        &mut self,
        (service, command): (u64, u64),
        arguments: &[u64],
        kinds: &[u64],
    ) -> Result<[u64; 3], ScmError> {
        if arguments.len() > ARGUMENT_REGISTERS || kinds.len() != arguments.len() {
            return Err(ScmError::TooManyArguments);
        }
        let mut registers = [0u64; 8];
        registers[0] = function_id(service, command);
        registers[1] = argument_info(kinds);
        registers[2..2 + arguments.len()].copy_from_slice(arguments);
        for _ in 0..=BUSY_RETRIES {
            let answer = self.issue(registers);
            match answer[0] as i64 {
                0 => return Ok([answer[1], answer[2], answer[3]]),
                BUSY => self.monitor.pause(BUSY_PAUSE_MS),
                status => return Err(ScmError::Refused(status)),
            }
        }
        Err(ScmError::Refused(BUSY))
    }

    fn pas(&mut self, command: u64, arguments: &[u64], kinds: &[u64]) -> Result<(), ScmError> {
        match self.call((SERVICE_PIL, command), arguments, kinds)?[0] {
            0 => Ok(()),
            failure => Err(ScmError::Failed(failure)),
        }
    }

    /// Whether TrustZone has the call `service`'s `command`.
    pub fn is_available(&mut self, service: u64, command: u64) -> bool {
        let wanted = function_id(service, command);
        self.call((SERVICE_INFO, INFO_IS_CALL_AVAILABLE), &[wanted], &[VALUE])
            .is_ok_and(|result| result[0] != 0)
    }

    /// Whether the PAS can start peripheral `peripheral`.
    pub fn pas_supported(&mut self, peripheral: u32) -> bool {
        self.is_available(SERVICE_PIL, PAS_IS_SUPPORTED)
            && self
                .call(
                    (SERVICE_PIL, PAS_IS_SUPPORTED),
                    &[peripheral.into()],
                    &[VALUE],
                )
                .is_ok_and(|result| result[0] != 0)
    }

    /// Hands the firmware's metadata (its ELF headers and hash segment, at physical address
    /// `metadata`) to the PAS of `peripheral`, which checks its signature.
    pub fn pas_init_image(&mut self, peripheral: u32, metadata: u64) -> Result<(), ScmError> {
        self.pas(
            PAS_INIT_IMAGE,
            &[peripheral.into(), metadata],
            &[VALUE, READ_WRITE],
        )
    }

    /// Tells the PAS the firmware of `peripheral` is loaded at `address`, `bytes` long.
    pub fn pas_mem_setup(
        &mut self,
        peripheral: u32,
        address: u64,
        bytes: u64,
    ) -> Result<(), ScmError> {
        self.pas(
            PAS_MEM_SETUP,
            &[peripheral.into(), address, bytes],
            &[VALUE; 3],
        )
    }

    /// Checks the loaded firmware of `peripheral` against its metadata and starts it.
    pub fn pas_auth_and_reset(&mut self, peripheral: u32) -> Result<(), ScmError> {
        self.pas(PAS_AUTH_AND_RESET, &[peripheral.into()], &[VALUE])
    }

    /// Stops `peripheral`.
    pub fn pas_shutdown(&mut self, peripheral: u32) -> Result<(), ScmError> {
        self.pas(PAS_SHUTDOWN, &[peripheral.into()], &[VALUE])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    struct Scripted {
        answers: Vec<[u64; 8]>,
        calls: Vec<[u64; 8]>,
        pauses: u32,
    }

    impl SecureMonitor for &mut Scripted {
        fn call(&mut self, registers: [u64; 8]) -> [u64; 8] {
            self.calls.push(registers);
            self.answers.remove(0)
        }
        fn pause(&mut self, _milliseconds: u32) {
            self.pauses += 1;
        }
    }

    #[test]
    fn a_pas_call_carries_the_sip_function_and_its_argument_word() {
        assert_eq!(function_id(SERVICE_PIL, PAS_INIT_IMAGE), 0x4200_0201);
        assert_eq!(argument_info(&[VALUE, READ_WRITE]), 0x82);
        let mut monitor = Scripted {
            answers: alloc::vec![[0; 8]],
            calls: Vec::new(),
            pauses: 0,
        };
        Scm::new(&mut monitor)
            .pas_init_image(1, 0x8000_0000)
            .unwrap();
        assert_eq!(monitor.calls[0][..4], [0x4200_0201, 0x82, 1, 0x8000_0000]);
    }

    #[test]
    fn an_interrupted_call_resumes_its_session_and_a_busy_one_is_retried() {
        let mut interrupted = [0u64; 8];
        interrupted[0] = INTERRUPTED;
        interrupted[SESSION_REGISTER] = 0x77;
        let busy = [BUSY as u64, 0, 0, 0, 0, 0, 0, 0];
        let mut monitor = Scripted {
            answers: alloc::vec![interrupted, busy, [0; 8]],
            calls: Vec::new(),
            pauses: 0,
        };
        Scm::new(&mut monitor).pas_auth_and_reset(1).unwrap();
        assert_eq!(monitor.calls[1][0], INTERRUPTED);
        assert_eq!(monitor.calls[1][SESSION_REGISTER], 0x77);
        assert_eq!(
            monitor.calls[2][0],
            function_id(SERVICE_PIL, PAS_AUTH_AND_RESET)
        );
        assert_eq!(monitor.pauses, 1);
    }

    #[test]
    fn a_failed_service_result_is_an_error() {
        let mut monitor = Scripted {
            answers: alloc::vec![[0, 5, 0, 0, 0, 0, 0, 0]],
            calls: Vec::new(),
            pauses: 0,
        };
        assert_eq!(
            Scm::new(&mut monitor).pas_shutdown(1),
            Err(ScmError::Failed(5))
        );
    }
}
