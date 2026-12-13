use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::PerfError;

pub(crate) fn unix_time_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

pub(crate) fn write_json_atomically(path: &Path, value: &impl Serialize) -> Result<(), PerfError> {
    let json = serde_json::to_vec_pretty(value).map_err(PerfError::SerializeArtifact)?;
    let temporary = path.with_extension("json.tmp");
    #[expect(
        clippy::disallowed_methods,
        reason = "profile run artifact JSON staged inside this profile run's own directory; read only by the harness, not a published product."
    )]
    fs::write(&temporary, json).map_err(|source| PerfError::WriteArtifact {
        path: temporary.clone(),
        source,
    })?;
    neomacs_atomic_publish::publish_staged_path(&temporary, path).map_err(|err| {
        PerfError::WriteArtifact {
            path: path.to_path_buf(),
            source: err.into_io_error(),
        }
    })
}
