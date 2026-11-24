//! Lossless conversion for local paths represented by text editors.
use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};
pub fn path_text(path: &Path) -> Result<&str> {
    let text = path.to_str().context("This path contains non-UTF-8 bytes that the text editor cannot preserve. Nothing was changed.")?;
    ensure!(
        !text.contains(['\n', '\r']),
        "This path contains a line break that the text editor cannot preserve. Nothing was changed."
    );
    Ok(text)
}
pub fn folders_text(paths: &[PathBuf]) -> Result<String> {
    paths
        .iter()
        .map(|p| path_text(p))
        .collect::<Result<Vec<_>>>()
        .map(|v| v.join("\n"))
}
pub fn parse_folders(text: &str) -> Vec<PathBuf> {
    text.split('\n')
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_paths_roundtrip_and_unrepresentable_paths_fail() {
        let paths = vec![
            PathBuf::from("/home/user/Documents "),
            PathBuf::from("/home/user/ Pictures"),
        ];
        assert_eq!(parse_folders(&folders_text(&paths).unwrap()), paths);
        assert!(folders_text(&[PathBuf::from("/home/user/a\nb")]).is_err());
        use std::os::unix::ffi::OsStringExt;
        assert!(
            path_text(&PathBuf::from(std::ffi::OsString::from_vec(vec![
                b'/', 255
            ])))
            .is_err()
        );
    }
}
