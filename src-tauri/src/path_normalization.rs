//! Cross-platform path normalization for sync comparisons.
//!
//! On Windows: long-path (`\\?\`) prefixes, UNC handling, and case-insensitive equality.

#[cfg(windows)]
const MAX_PATH: usize = 260;

/// Returns true when `path` is a UNC path (`\\server\share\...`).
#[cfg(windows)]
pub fn is_unc(path: &str) -> bool {
    let path = path.trim();
    if path.starts_with(r"\\?\UNC\") {
        return true;
    }
    path.starts_with(r"\\")
        && !path.starts_with(r"\\?\")
        && path.len() >= 3
        && path.as_bytes().get(2) != Some(&b'\\')
}

/// Normalizes a path for stable comparison and filesystem access on Windows.
pub fn normalize_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    #[cfg(windows)]
    {
        normalize_windows_path(trimmed)
    }

    #[cfg(not(windows))]
    {
        trimmed.replace('\\', "/")
    }
}

/// Returns true when `path` is the same as or nested under `root`.
/// Strips Windows extended-length prefixes (`\\?\`, `\\?\UNC\`) and non-root trailing
/// separators so equivalent conventional and extended paths compare identically.
fn compare_key(path: &str) -> String {
    let normalized = normalize_path(path);
    #[cfg(windows)]
    {
        let stripped = if let Some(unc) = normalized.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{unc}")
        } else if let Some(rest) = normalized.strip_prefix(r"\\?\") {
            rest.to_string()
        } else {
            normalized
        };
        let bytes = stripped.as_bytes();
        let is_drive_root = bytes.len() == 3 && bytes[1] == b':' && bytes[2] == b'\\';
        let trimmed = if is_drive_root {
            stripped
        } else {
            let t = stripped.trim_end_matches('\\');
            if t.len() == 2 && t.as_bytes()[1] == b':' {
                format!("{t}\\")
            } else {
                t.to_string()
            }
        };
        trimmed.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        if normalized.len() > 1 {
            normalized.trim_end_matches('/').to_string()
        } else {
            normalized
        }
    }
}

fn key_is_within_root(path_key: &str, root_key: &str) -> bool {
    if path_key == root_key {
        return true;
    }

    #[cfg(windows)]
    const SEP: char = '\\';
    #[cfg(not(windows))]
    const SEP: char = '/';

    if root_key.ends_with(SEP) {
        path_key.starts_with(root_key)
    } else {
        path_key.starts_with(root_key) && path_key[root_key.len()..].starts_with(SEP)
    }
}

/// Returns true when `path` is equal to `root` or strictly inside `root`.
///
/// Both arguments are normalized the same way as sync paths, including
/// `\\?\` vs conventional Windows paths and UNC extended prefixes.
#[cfg(test)]
pub fn path_is_within_root(path: &str, root: &str) -> bool {
    key_is_within_root(&compare_key(path), &compare_key(root))
}

/// Returns true when one folder root is the same as or nested inside the other.
pub fn pair_roots_nested(left: &str, right: &str) -> bool {
    let left_key = compare_key(left);
    let right_key = compare_key(right);
    key_is_within_root(&left_key, &right_key) || key_is_within_root(&right_key, &left_key)
}

/// Compares two paths after normalization (case-insensitive on Windows).
pub fn paths_equal(a: &str, b: &str) -> bool {
    compare_key(a) == compare_key(b)
}

#[cfg(windows)]
fn has_drive_prefix(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
}

#[cfg(windows)]
fn has_dot_or_dotdot_segment(path: &str) -> bool {
    path.split('\\').any(|seg| matches!(seg, "." | ".."))
}

#[cfg(windows)]
fn has_trailing_dot_or_space_segment(path: &str) -> bool {
    path.split('\\')
        .any(|seg| !matches!(seg, "." | "..") && (seg.ends_with('.') || seg.ends_with(' ')))
}

/// Converts a path to an extended-length Windows path when beneficial
/// (long paths >= 248 chars, UNC paths, or segments with trailing dots/spaces).
pub fn to_long_path(path: &str) -> String {
    let normalized = normalize_path(path);
    #[cfg(windows)]
    {
        if normalized.starts_with(r"\\?\") {
            return normalized;
        }
        if is_unc(&normalized) {
            let rest = normalized.trim_start_matches('\\');
            return format!(r"\\?\UNC\{rest}");
        }
        if has_drive_prefix(&normalized)
            && !has_dot_or_dotdot_segment(&normalized)
            && (normalized.len() >= 248 || has_trailing_dot_or_space_segment(&normalized))
        {
            return format!(r"\\?\{}", normalized);
        }
        normalized
    }

    #[cfg(not(windows))]
    {
        normalized
    }
}

#[cfg(windows)]
fn normalize_windows_path(path: &str) -> String {
    let path = path.replace('/', "\\");

    if path.starts_with(r"\\?\") {
        return path;
    }

    if path.starts_with(r"\\") {
        if path.starts_with(r"\\?\UNC\") {
            return path;
        }
        // UNC: \\server\share\...
        let without_prefix = path.trim_start_matches('\\');
        if without_prefix.contains('\\') {
            return format!(r"\\?\UNC\{without_prefix}");
        }
        return path;
    }

    if path.len() >= MAX_PATH && has_drive_prefix(&path) && !has_dot_or_dotdot_segment(&path) {
        return format!(r"\\?\{}", path);
    }

    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_path_normalizes_to_empty() {
        assert_eq!(normalize_path("   "), "");
    }

    #[cfg(windows)]
    #[test]
    fn unc_path_detected() {
        assert!(is_unc(r"\\server\share\folder"));
        assert!(!is_unc(r"C:\folder"));
        assert!(is_unc(r"\\?\UNC\server\share"));
    }

    #[cfg(windows)]
    #[test]
    fn unc_normalizes_to_extended_unc() {
        let normalized = normalize_path(r"\\server\share\file.txt");
        assert!(normalized.starts_with(r"\\?\UNC\server\share"));
    }

    #[cfg(windows)]
    #[test]
    fn long_path_gets_prefix() {
        let long = format!(r"C:\{}", "a".repeat(300));
        let normalized = normalize_path(&long);
        assert!(normalized.starts_with(r"\\?\"));
    }

    #[cfg(windows)]
    #[test]
    fn paths_equal_is_case_insensitive() {
        assert!(paths_equal(r"C:\Users\Docs\file.txt", r"c:\users\docs\file.txt"));
    }

    #[cfg(not(windows))]
    #[test]
    fn paths_equal_is_case_sensitive() {
        assert!(paths_equal("/tmp/a", "/tmp/a"));
        assert!(!paths_equal("/tmp/A", "/tmp/a"));
    }

    #[cfg(windows)]
    #[test]
    fn to_long_path_preserves_already_extended() {
        let extended = r"\\?\C:\already";
        assert_eq!(to_long_path(extended), extended);
    }

    #[cfg(windows)]
    #[test]
    fn path_is_within_root_matches_conventional_under_extended_unc() {
        let root = r"\\?\UNC\server\share\sync";
        let event = r"\\server\share\sync\file.txt";
        assert!(path_is_within_root(event, root));
        assert!(!path_is_within_root(r"\\server\share\other\file.txt", root));
    }

    #[cfg(windows)]
    #[test]
    fn path_is_within_root_is_case_insensitive() {
        assert!(path_is_within_root(r"C:\Users\Docs\file.txt", r"c:\users\docs"));
        assert!(!path_is_within_root(r"C:\Users\Documents\file.txt", r"c:\users\docs"));
    }

    #[cfg(not(windows))]
    #[test]
    fn path_is_within_root_respects_directory_boundary() {
        assert!(path_is_within_root("/tmp/a/b", "/tmp/a"));
        assert!(!path_is_within_root("/tmp/ab", "/tmp/a"));
    }

    #[test]
    fn pair_roots_nested_detects_subfolder() {
        assert!(pair_roots_nested(r"C:\Users\Docs\Projects", r"C:\Users\Docs"));
        assert!(pair_roots_nested(r"C:\Users\Docs", r"C:\Users\Docs\Projects"));
    }

    #[test]
    fn pair_roots_nested_rejects_sibling_paths() {
        assert!(!pair_roots_nested(r"C:\Users\Docs", r"C:\Users\Photos"));
    }

    #[cfg(not(windows))]
    #[test]
    fn pair_roots_nested_respects_directory_boundary() {
        assert!(!pair_roots_nested("/tmp/ab", "/tmp/a"));
        assert!(pair_roots_nested("/tmp/a/b", "/tmp/a"));
    }

    #[cfg(windows)]
    #[test]
    fn paths_equal_and_nested_handle_verbatim_prefix_and_trailing_slashes() {
        assert!(paths_equal(r"\\?\C:\Docs", r"C:\Docs"));
        assert!(paths_equal(r"C:\Docs\", r"C:\Docs"));
        assert!(paths_equal(r"\\?\UNC\server\share\dir", r"\\server\share\dir"));
        assert!(path_is_within_root(r"\\?\C:\Docs\Sub\File.txt", r"C:\Docs"));
        assert!(pair_roots_nested(r"\\?\C:\Docs\Sub", r"C:\Docs\"));
        assert!(!paths_equal(r"C:\Docs", r"C:\Docs2"));
    }

    #[cfg(windows)]
    #[test]
    fn to_long_path_ignores_dot_segments_but_prefixes_trailing_dot_or_space() {
        assert_eq!(to_long_path(r"C:\Docs\.\Projects"), r"C:\Docs\.\Projects");
        assert_eq!(to_long_path(r"C:\Docs\..\Projects"), r"C:\Docs\..\Projects");
        assert_eq!(to_long_path(r"C:\Docs\trailing."), r"\\?\C:\Docs\trailing.");
        assert_eq!(to_long_path(r"C:\Docs\trailing \file.txt"), r"\\?\C:\Docs\trailing \file.txt");
    }
}
