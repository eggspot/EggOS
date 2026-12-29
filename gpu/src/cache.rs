//! Keeps machine code, so that a game doesn't stutter while a shader is compiled again: in
//! memory for this run, and in files for the next.

use crate::driver::{CodeCache, Facts, GpuError};
use crate::system::{Lock, System};
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::hash::{Hash, Hasher};
use eggos_crypto::sha2::Sha256;

/// The name of what something was made from.
pub type Key = [u8; 32];

/// The start of a file, whose version is the last byte.
const MAGIC: [u8; 8] = *b"EGGGPU\0\x01";
const HEADER_BYTES: usize = MAGIC.len() + size_of::<Key>();
/// When there are more files than this, half of them go.
const MOST_FILES: usize = 1 << 15;

struct Digest(Sha256);

impl Hasher for Digest {
    fn finish(&self) -> u64 {
        0
    }

    fn write(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }
}

/// A name for all that `parts` hashes.
pub fn key_of(parts: &impl Hash) -> Key {
    let mut digest = Digest(Sha256::new());
    parts.hash(&mut digest);
    digest.0.finish()
}

/// Machine code by what it was made from.
pub struct ShaderCache {
    system: Arc<dyn System>,
    /// Where the files for this GPU and this compiler are.
    directory: Option<String>,
    known: Lock<BTreeMap<Key, Arc<Vec<u8>>>>,
}

impl core::fmt::Debug for ShaderCache {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ShaderCache")
            .field("directory", &self.directory)
            .finish_non_exhaustive()
    }
}

fn file_name(key: &Key) -> String {
    use core::fmt::Write;
    let mut name = String::with_capacity(size_of::<Key>() * 2);
    for byte in key {
        let _ = write!(name, "{byte:02x}");
    }
    name
}

impl ShaderCache {
    pub fn new(system: Arc<dyn System>, facts: &Facts) -> Self {
        let directory = system.cache_directory().map(|parent| {
            format!(
                "{parent}/gpu/{:04x}-{:04x}-{}",
                facts.vendor, facts.device, facts.code_version
            )
        });
        if let Some(directory) = &directory {
            let names = system.names(directory);
            if names.len() > MOST_FILES {
                for name in &names[..MOST_FILES / 2] {
                    system.remove_file(&format!("{directory}/{name}"));
                }
            }
        }
        Self {
            system,
            directory,
            known: Lock::new(BTreeMap::new()),
        }
    }

    fn read(&self, key: &Key) -> Option<Vec<u8>> {
        let directory = self.directory.as_ref()?;
        let path = format!("{directory}/{}", file_name(key));
        let bytes = self.system.read_file(&path).ok()?;
        let (header, code) = bytes.split_at_checked(HEADER_BYTES)?;
        let mut digest = Sha256::new();
        digest.update(code);
        let is_whole = header.starts_with(&MAGIC) && header[MAGIC.len()..] == digest.finish();
        is_whole.then(|| code.to_vec())
    }

    fn write(&self, key: &Key, code: &[u8]) {
        let Some(directory) = &self.directory else {
            return;
        };
        let mut digest = Sha256::new();
        digest.update(code);
        let mut bytes = Vec::with_capacity(HEADER_BYTES + code.len());
        bytes.extend(MAGIC);
        bytes.extend(digest.finish());
        bytes.extend(code);
        let path = format!("{directory}/{}", file_name(key));
        let _ = self.system.write_file(&path, &bytes);
    }

    /// What is known already, for a program that keeps it itself.
    pub fn known(&self) -> Vec<(Key, Arc<Vec<u8>>)> {
        self.known.with(|known| {
            known
                .iter()
                .map(|(key, code)| (*key, Arc::clone(code)))
                .collect()
        })
    }

    /// Takes what a program kept.
    pub fn add(&self, key: Key, code: Vec<u8>) {
        self.known.with(|known| {
            known.entry(key).or_insert_with(|| Arc::new(code));
        });
    }
}

impl CodeCache for ShaderCache {
    fn find(
        &self,
        key: &Key,
        make: &mut dyn FnMut() -> Result<Vec<u8>, GpuError>,
    ) -> Result<Vec<u8>, GpuError> {
        if let Some(code) = self.known.with(|known| known.get(key).cloned()) {
            return Ok(code.to_vec());
        }
        let code = match self.read(key) {
            Some(code) => code,
            None => {
                let code = make()?;
                self.write(key, &code);
                code
            }
        };
        self.add(*key, code.clone());
        Ok(code)
    }
}
/// Compiles every time: for the few shaders that are a driver's own.
pub(crate) struct NoCache;

impl CodeCache for NoCache {
    fn find(
        &self,
        _key: &[u8; 32],
        make: &mut dyn FnMut() -> Result<Vec<u8>, GpuError>,
    ) -> Result<Vec<u8>, GpuError> {
        make()
    }
}
