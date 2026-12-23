//! Compiled shader bytecode kept on disk between runs.
//!
//! On DX12 the backend compiles each pipeline stage's HLSL with FXC or DXC on
//! every launch: with FXC, about 21 of the ~30 ms the renderer's pipeline set
//! takes. wgpu's `PipelineCache` does not cover DX12 (wgpu-core accepts cache
//! data from Vulkan only), so the neomacs-deps wgpu-hal fork asks an
//! embedder's `ShaderBlobStore` for a stage's bytecode before compiling it.
//! [`DiskShaderBlobs`] is that store, and [`attach`] gives it to a device.
//!
//! Vulkan and Metal compile the whole set in a few milliseconds, and their
//! drivers keep caches of their own, so [`attach`] leaves them alone.
//!
//! Each blob is one file, named by the SHA-256 of the backend's request
//! identity. The file repeats that digest and holds the bytecode's own
//! SHA-256, so a torn, damaged or misplaced file is a miss, never bytecode
//! handed to D3D12. Writes happen on a background thread, off the compile
//! threads.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use sha2::{Digest, Sha256};

/// Overrides the cache directory with an absolute path; any other value
/// turns the cache off.
pub const CACHE_DIR_VARIABLE: &str = "NEOMACS_SHADER_CACHE_DIR";

/// Where the shader blob cache lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CacheLocation {
    Directory(PathBuf),
    /// [`CACHE_DIR_VARIABLE`] is set, but not to an absolute path.
    Disabled,
    /// No override, and no per-user cache root on this platform.
    Unknown,
}

impl CacheLocation {
    /// The location the environment names: [`CACHE_DIR_VARIABLE`], else
    /// `%LOCALAPPDATA%\neomacs\shader-cache` on Windows.
    pub fn from_environment() -> Self {
        Self::from_sources(std::env::var_os(CACHE_DIR_VARIABLE), default_root())
    }

    fn from_sources(explicit: Option<OsString>, default_root: Option<PathBuf>) -> Self {
        match explicit.map(PathBuf::from) {
            Some(path) if path.is_absolute() => Self::Directory(path),
            Some(_) => Self::Disabled,
            None => default_root
                .filter(|root| root.is_absolute())
                .map_or(Self::Unknown, |root| {
                    Self::Directory(root.join("neomacs").join("shader-cache"))
                }),
        }
    }
}

/// The per-user cache root. Only DX12 uses the cache.
fn default_root() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

/// The SHA-256 of a request identity: a blob's name and its file's first
/// check.
#[derive(Clone, Copy, PartialEq, Eq)]
struct BlobKey([u8; 32]);

impl BlobKey {
    fn of(identity: &[u8]) -> Self {
        Self(Sha256::digest(identity).into())
    }

    fn file_name(self) -> String {
        let mut name = String::with_capacity(69);
        for byte in self.0 {
            use std::fmt::Write as _;
            let _ = write!(name, "{byte:02x}");
        }
        name.push_str(".blob");
        name
    }
}

/// Why a blob file was not used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlobDefect {
    /// Not a blob file of this format.
    Magic,
    /// A blob for another request.
    Key,
    /// Shorter or longer than its header says.
    Length,
    /// The bytecode is not what was stored.
    Digest,
}

/// The blob file format: magic, request key, bytecode SHA-256, bytecode
/// length (u64 LE), bytecode.
mod format {
    use super::{BlobDefect, BlobKey, Digest as _, Sha256};

    pub(super) const MAGIC: &[u8; 8] = b"NMSHBLB1";
    const HEADER: usize = MAGIC.len() + 32 + 32 + 8;

    pub(super) fn encode(key: BlobKey, bytecode: &[u8]) -> Vec<u8> {
        let mut file = Vec::with_capacity(HEADER + bytecode.len());
        file.extend_from_slice(MAGIC);
        file.extend_from_slice(&key.0);
        file.extend_from_slice(&Sha256::digest(bytecode));
        file.extend_from_slice(&(bytecode.len() as u64).to_le_bytes());
        file.extend_from_slice(bytecode);
        file
    }

    pub(super) fn decode(key: BlobKey, file: &[u8]) -> Result<&[u8], BlobDefect> {
        let Some((header, bytecode)) = file.split_at_checked(HEADER) else {
            return Err(if file.starts_with(MAGIC) {
                BlobDefect::Length
            } else {
                BlobDefect::Magic
            });
        };
        let (magic, rest) = header.split_at(MAGIC.len());
        let (stored_key, rest) = rest.split_at(32);
        let (digest, length) = rest.split_at(32);
        if magic != MAGIC {
            return Err(BlobDefect::Magic);
        }
        if stored_key != key.0 {
            return Err(BlobDefect::Key);
        }
        let length = u64::from_le_bytes(length.try_into().expect("8-byte length field"));
        if u64::try_from(bytecode.len()) != Ok(length) {
            return Err(BlobDefect::Length);
        }
        if Sha256::digest(bytecode).as_slice() != digest {
            return Err(BlobDefect::Digest);
        }
        Ok(bytecode)
    }
}

/// How a cache has served the compiles it was asked about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlobCacheStats {
    /// Requests answered from disk.
    pub hits: u32,
    /// Requests with no usable file: the backend compiled them.
    pub misses: u32,
    /// Misses whose file existed but failed a check; such files are removed.
    pub defects: u32,
}

/// A blob to publish, and where.
type WriteJob = (PathBuf, Vec<u8>);

/// The background writer: started by the first store, stopped and joined
/// when the cache drops.
#[derive(Debug)]
struct Writer {
    jobs: mpsc::Sender<WriteJob>,
    thread: std::thread::JoinHandle<()>,
}

/// Shader blobs in one directory, one file per compile request.
#[derive(Debug)]
pub struct DiskShaderBlobs {
    dir: PathBuf,
    writer: Mutex<Option<Writer>>,
    hits: AtomicU32,
    misses: AtomicU32,
    defects: AtomicU32,
}

impl DiskShaderBlobs {
    /// A cache in DIR. Nothing touches the disk until the first request.
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            writer: Mutex::new(None),
            hits: AtomicU32::new(0),
            misses: AtomicU32::new(0),
            defects: AtomicU32::new(0),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn stats(&self) -> BlobCacheStats {
        BlobCacheStats {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            defects: self.defects.load(Ordering::Relaxed),
        }
    }

    /// The bytecode stored for IDENTITY, checked against its digests.
    pub fn load_identity(&self, identity: &[u8]) -> Option<Vec<u8>> {
        let key = BlobKey::of(identity);
        let path = self.dir.join(key.file_name());
        let file = match std::fs::read(&path) {
            Ok(file) => file,
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::debug!(path = %path.display(), %error, "shader blob unreadable");
                }
                self.misses.fetch_add(1, Ordering::Relaxed);
                return None;
            }
        };
        match format::decode(key, &file) {
            Ok(bytecode) => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                Some(bytecode.to_vec())
            }
            Err(defect) => {
                tracing::warn!(path = %path.display(), ?defect, "shader blob rejected; recompiling");
                // The compile that follows stores a good blob in its place.
                let _ = std::fs::remove_file(&path);
                self.defects.fetch_add(1, Ordering::Relaxed);
                self.misses.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    /// Queue BYTECODE, compiled for IDENTITY, for the background writer.
    pub fn store_identity(&self, identity: &[u8], bytecode: &[u8]) {
        let key = BlobKey::of(identity);
        let job = (
            self.dir.join(key.file_name()),
            format::encode(key, bytecode),
        );
        let mut writer = self
            .writer
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if writer.is_none() {
            *writer = self.start_writer();
        }
        let Some(running) = writer.as_ref() else {
            return;
        };
        if running.jobs.send(job).is_err() {
            tracing::debug!("shader blob writer stopped; blob not kept");
        }
    }

    /// Wait until every queued blob is on disk (or has failed to get there).
    /// A later store starts a new writer.
    pub fn flush(&self) {
        let writer = self
            .writer
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take();
        if let Some(Writer { jobs, thread }) = writer {
            drop(jobs);
            let _ = thread.join();
        }
    }

    fn start_writer(&self) -> Option<Writer> {
        let (jobs, queue) = mpsc::channel::<WriteJob>();
        let dir = self.dir.clone();
        let spawned = std::thread::Builder::new()
            .name("gpu-shader-blobs".into())
            .spawn(move || {
                if let Err(error) = std::fs::create_dir_all(&dir) {
                    tracing::warn!(dir = %dir.display(), %error, "shader blob cache unavailable");
                    return;
                }
                for (path, file) in queue {
                    if let Err(error) = neomacs_atomic_publish::write_atomically(&path, &file) {
                        tracing::debug!(path = %path.display(), %error, "shader blob not kept");
                    }
                }
            });
        match spawned {
            Ok(thread) => Some(Writer { jobs, thread }),
            Err(error) => {
                tracing::warn!(%error, "shader blob writer did not start; blobs not kept");
                None
            }
        }
    }
}

impl Drop for DiskShaderBlobs {
    /// Finish the queued writes: a later run reads them.
    fn drop(&mut self) {
        self.flush();
    }
}

#[cfg(target_os = "windows")]
impl wgpu::hal::dx12::ShaderBlobStore for DiskShaderBlobs {
    fn load(&self, request: &wgpu::hal::dx12::ShaderBlobRequest<'_>) -> Option<Vec<u8>> {
        self.load_identity(&request.identity())
    }

    fn store(&self, request: &wgpu::hal::dx12::ShaderBlobRequest<'_>, bytecode: &[u8]) {
        self.store_identity(&request.identity(), bytecode);
    }
}

/// What [`attach`] did.
#[derive(Debug)]
pub enum Attach {
    /// The device keeps its compiled shaders in this cache.
    Attached(Arc<DiskShaderBlobs>),
    /// The device is not DX12; its compiles are cheap.
    NotDx12,
    /// [`CACHE_DIR_VARIABLE`] turned the cache off.
    Disabled,
    /// There is nowhere to keep it.
    NoLocation,
    /// The device already has a store.
    AlreadyAttached,
}

/// Give DEVICE the shader blob cache the environment names, before it
/// compiles its first pipeline.
pub fn attach(device: &wgpu::Device) -> Attach {
    attach_at(device, CacheLocation::from_environment())
}

/// Give DEVICE a shader blob cache at LOCATION.
pub fn attach_at(device: &wgpu::Device, location: CacheLocation) -> Attach {
    let outcome = match location {
        CacheLocation::Directory(dir) => attach_dx12(device, dir),
        CacheLocation::Disabled => Attach::Disabled,
        CacheLocation::Unknown => Attach::NoLocation,
    };
    tracing::debug!(?outcome, "shader blob cache");
    outcome
}

#[cfg(target_os = "windows")]
fn attach_dx12(device: &wgpu::Device, dir: PathBuf) -> Attach {
    // SAFETY: the guard is only used to hand the device a store; nothing
    // destroys or otherwise touches the raw device through it.
    let Some(hal) = (unsafe { device.as_hal::<wgpu::hal::api::Dx12>() }) else {
        return Attach::NotDx12;
    };
    let blobs = Arc::new(DiskShaderBlobs::new(dir));
    match hal.set_shader_blob_store(blobs.clone()) {
        Ok(()) => Attach::Attached(blobs),
        Err(_) => Attach::AlreadyAttached,
    }
}

#[cfg(not(target_os = "windows"))]
fn attach_dx12(_device: &wgpu::Device, _dir: PathBuf) -> Attach {
    Attach::NotDx12
}

#[cfg(test)]
#[path = "shader_blob_cache/tests/shader_blob_cache_test.rs"]
mod tests;
