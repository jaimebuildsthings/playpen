//! `file-fence fill`: writes a run's read-only config files into a volume.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;

/// Write the files given on stdin as a JSON object {name: content} into /v.
pub(crate) fn fill() -> Result<(), String> {
    let files: BTreeMap<String, String> =
        serde_json::from_reader(std::io::stdin()).map_err(|e| format!("bad input: {e}"))?;
    for (name, content) in files {
        if name.is_empty() || name.starts_with('.') || name.contains('/') {
            return Err(format!("bad file name {name:?}"));
        }
        let path = format!("/v/{name}");
        std::fs::write(&path, content).map_err(|e| format!("cannot write {path}: {e}"))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444))
            .map_err(|e| format!("cannot protect {path}: {e}"))?;
    }
    Ok(())
}
