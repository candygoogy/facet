//! Project automation behind `cargo xtask`.

pub mod bench_diff;
pub mod boundaries;
pub mod licences;
pub mod paths;
pub mod regsnap;
pub mod shipped;
pub mod sizes;
pub mod uselog;

/// The folder for measurement reports written without `--out`: `SNIP_RESULTS_DIR` when it
/// is set, otherwise the workspace's `target\results`.
pub fn results_dir() -> std::path::PathBuf {
    match std::env::var_os("SNIP_RESULTS_DIR") {
        Some(dir) if !dir.is_empty() => dir.into(),
        _ => std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\target\results"),
    }
}
