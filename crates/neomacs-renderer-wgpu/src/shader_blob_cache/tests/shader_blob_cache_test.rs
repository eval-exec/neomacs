use super::*;

fn cache_dir() -> tempfile::TempDir {
    tempfile::tempdir().expect("temporary shader blob directory")
}

#[test]
fn the_location_is_an_absolute_override_else_the_per_user_root() {
    let root = if cfg!(windows) {
        PathBuf::from(r"C:\Users\someone\AppData\Local")
    } else {
        PathBuf::from("/home/someone/.cache")
    };
    let explicit = root.join("elsewhere");
    assert_eq!(
        CacheLocation::from_sources(Some(explicit.clone().into()), Some(root.clone())),
        CacheLocation::Directory(explicit)
    );
    for off in ["", "off", "relative/dir"] {
        assert_eq!(
            CacheLocation::from_sources(Some(off.into()), Some(root.clone())),
            CacheLocation::Disabled,
            "{off:?}"
        );
    }
    assert_eq!(
        CacheLocation::from_sources(None, Some(root.clone())),
        CacheLocation::Directory(root.join("neomacs").join("shader-cache"))
    );
    assert_eq!(
        CacheLocation::from_sources(None, Some(PathBuf::from("relative"))),
        CacheLocation::Unknown
    );
    assert_eq!(
        CacheLocation::from_sources(None, None),
        CacheLocation::Unknown
    );
}

/// A blob stored by one cache is what a later cache on the same directory,
/// standing in for a later process, loads.
#[test]
fn a_stored_blob_is_what_a_later_cache_loads() {
    let dir = cache_dir();
    let identity = b"request A".as_slice();
    let bytecode = b"DXBC bytes".as_slice();

    let first = DiskShaderBlobs::new(dir.path().to_path_buf());
    assert_eq!(first.load_identity(identity), None);
    first.store_identity(identity, bytecode);
    first.flush();
    assert_eq!(
        first.stats(),
        BlobCacheStats {
            hits: 0,
            misses: 1,
            defects: 0
        }
    );
    drop(first);

    let later = DiskShaderBlobs::new(dir.path().to_path_buf());
    assert_eq!(later.load_identity(identity).as_deref(), Some(bytecode));
    assert_eq!(later.load_identity(b"request B"), None);
    assert_eq!(
        later.stats(),
        BlobCacheStats {
            hits: 1,
            misses: 1,
            defects: 0
        }
    );
}

/// Dropping the cache finishes its queued writes.
#[test]
fn dropping_the_cache_keeps_its_queued_blobs() {
    let dir = cache_dir();
    let cache = DiskShaderBlobs::new(dir.path().to_path_buf());
    for index in 0..16u8 {
        cache.store_identity(&[index], &[index; 64]);
    }
    drop(cache);
    let later = DiskShaderBlobs::new(dir.path().to_path_buf());
    for index in 0..16u8 {
        assert_eq!(later.load_identity(&[index]), Some(vec![index; 64]));
    }
}

/// A damaged file is a miss, never bytecode, and is removed so the compile
/// that follows can store a good one.
#[test]
fn a_damaged_blob_is_a_miss_and_is_removed() {
    let dir = cache_dir();
    let identity = b"request".as_slice();
    let cache = DiskShaderBlobs::new(dir.path().to_path_buf());
    cache.store_identity(identity, b"0123456789");
    cache.flush();
    let path = dir.path().join(BlobKey::of(identity).file_name());
    let mut file = std::fs::read(&path).expect("stored blob");
    let last = file.len() - 1;
    file[last] ^= 0xff;
    neomacs_atomic_publish::write_atomically(&path, &file).expect("damage the blob");

    assert_eq!(cache.load_identity(identity), None);
    assert!(!path.exists(), "a rejected blob is removed");
    assert_eq!(
        cache.stats(),
        BlobCacheStats {
            hits: 0,
            misses: 1,
            defects: 1
        }
    );
}

#[test]
fn decode_rejects_every_defect() {
    let key = BlobKey::of(b"request");
    let file = format::encode(key, b"bytecode");
    assert_eq!(format::decode(key, &file), Ok(b"bytecode".as_slice()));

    assert_eq!(
        format::decode(BlobKey::of(b"another request"), &file),
        Err(BlobDefect::Key)
    );
    assert_eq!(
        format::decode(key, &file[..file.len() - 1]),
        Err(BlobDefect::Length)
    );
    assert_eq!(format::decode(key, &file[..20]), Err(BlobDefect::Length));
    let mut longer = file.clone();
    longer.push(0);
    assert_eq!(format::decode(key, &longer), Err(BlobDefect::Length));
    let mut foreign = file.clone();
    foreign[0] ^= 1;
    assert_eq!(format::decode(key, &foreign), Err(BlobDefect::Magic));
    assert_eq!(format::decode(key, b"tiny"), Err(BlobDefect::Magic));
    let mut altered = file;
    let last = altered.len() - 1;
    altered[last] ^= 1;
    assert_eq!(format::decode(key, &altered), Err(BlobDefect::Digest));
}

/// On DX12, a second device compiling the renderer's pipeline set with the
/// same cache directory compiles nothing and stores nothing new: every stage
/// it needs was stored by the first. On any other backend the cache is not
/// attached.
///
/// Lookup counts are not compared: two programs whose leaders share a stage
/// can look it up at the same moment on different threads, and both go to
/// the store.
#[test]
fn a_later_dx12_device_loads_every_stage_the_first_compiled() {
    let dir = cache_dir();
    let compile_with_cache = || {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let adapter =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
                .expect("the shader blob cache test requires a real wgpu adapter");
        let (device, _queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .expect("shader blob cache test device");
        let attach = attach_at(&device, CacheLocation::Directory(dir.path().to_path_buf()));
        let backend = adapter.get_info().backend;
        let _set = crate::RenderPipelineSet::compile(&device, wgpu::TextureFormat::Bgra8UnormSrgb);
        (backend, attach)
    };

    let (backend, first) = compile_with_cache();
    if backend != wgpu::Backend::Dx12 {
        assert!(matches!(first, Attach::NotDx12), "{backend:?}: {first:?}");
        return;
    }
    let Attach::Attached(first) = first else {
        panic!("a DX12 device takes the cache: {first:?}");
    };
    first.flush();
    let compiled = first.stats();
    assert!(
        compiled.misses > 0,
        "the first device compiles: {compiled:?}"
    );
    assert_eq!(compiled.hits, 0);
    drop(first);
    let stored = blob_files(dir.path());
    assert!(!stored.is_empty(), "the first device stores its stages");

    let (_, later) = compile_with_cache();
    let Attach::Attached(later) = later else {
        panic!("a DX12 device takes the cache: {later:?}");
    };
    later.flush();
    let loaded = later.stats();
    assert_eq!(
        (loaded.misses, loaded.defects),
        (0, 0),
        "the later device compiles nothing: {loaded:?}"
    );
    assert!(loaded.hits > 0, "{loaded:?}");
    assert_eq!(
        blob_files(dir.path()),
        stored,
        "the later device stores nothing new"
    );
}

fn blob_files(dir: &Path) -> Vec<std::ffi::OsString> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .expect("shader blob directory")
        .map(|entry| entry.expect("shader blob entry").file_name())
        .collect();
    names.sort();
    names
}
