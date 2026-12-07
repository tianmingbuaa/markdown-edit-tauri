//! Hard path validation and note resolution for the active workspace.
//!
//! Frontend code only ever supplies workspace-relative, forward-slash paths.
//! Everything in this module treats that input as untrusted.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Markdown extensions accepted by the app, compared case-insensitively.
pub const MARKDOWN_EXTENSIONS: [&str; 2] = ["md", "markdown"];

/// Maximum byte length accepted for a single new file or folder name.
pub const MAX_ENTRY_NAME_BYTES: usize = 255;

/// Windows reserved device names, rejected on every platform so a workspace
/// created on Linux still opens on Windows.
const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Return `true` when `path` has an accepted Markdown extension.
pub fn is_markdown_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            MARKDOWN_EXTENSIONS
                .iter()
                .any(|allowed| extension.eq_ignore_ascii_case(allowed))
        })
}

/// Validate an untrusted relative note path and normalize it to forward slashes.
///
/// Rejects empty paths, absolute paths, Windows drive/UNC prefixes, backslash
/// separators, `.`/`..` components, empty segments, and non-Markdown files.
pub fn validate_relative_path(raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Err("Note path is empty.".to_string());
    }
    if raw.contains('\0') {
        return Err("Note path contains an invalid character.".to_string());
    }
    if raw.contains('\\') {
        return Err(format!(
            "Invalid note path \"{raw}\": backslashes are not allowed; use forward slashes."
        ));
    }
    if raw.starts_with('/') || Path::new(raw).is_absolute() {
        return Err(format!(
            "Invalid note path \"{raw}\": absolute paths are not allowed."
        ));
    }
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return Err(format!(
            "Invalid note path \"{raw}\": Windows drive paths are not allowed."
        ));
    }

    let mut components = Vec::new();
    for component in raw.split('/') {
        if component.is_empty() {
            return Err(format!(
                "Invalid note path \"{raw}\": empty path segments are not allowed."
            ));
        }
        if component == ".." {
            return Err(format!(
                "Invalid note path \"{raw}\": path traversal is not allowed."
            ));
        }
        if component == "." {
            return Err(format!(
                "Invalid note path \"{raw}\": current-directory segments are not allowed."
            ));
        }
        components.push(component);
    }
    if components.is_empty() {
        return Err("Note path is empty.".to_string());
    }

    let normalized = components.join("/");
    if !is_markdown_path(Path::new(&normalized)) {
        return Err(format!(
            "Invalid note path \"{raw}\": only .md and .markdown files are supported."
        ));
    }
    Ok(normalized)
}

/// An existing workspace-relative directory that passed validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDirectory {
    /// Normalized path relative to the workspace root, using forward slashes.
    /// An empty string means the workspace root itself.
    pub relative: String,
    /// Canonical filesystem path of the directory.
    pub absolute: PathBuf,
}

/// Validate an untrusted workspace-relative parent directory path.
///
/// An empty string is the workspace root. Otherwise the path must be relative,
/// forward-slash separated, and made of visible, non-empty segments without
/// `.`/`..` components or backslashes.
pub fn validate_parent_path(raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Ok(String::new());
    }
    if raw.contains('\0') {
        return Err("Folder path contains an invalid character.".to_string());
    }
    if raw.contains('\\') {
        return Err(format!(
            "Invalid folder path \"{raw}\": backslashes are not allowed; use forward slashes."
        ));
    }
    if raw.starts_with('/') || Path::new(raw).is_absolute() {
        return Err(format!(
            "Invalid folder path \"{raw}\": absolute paths are not allowed."
        ));
    }
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return Err(format!(
            "Invalid folder path \"{raw}\": Windows drive paths are not allowed."
        ));
    }

    let mut components = Vec::new();
    for component in raw.split('/') {
        if component.is_empty() {
            return Err(format!(
                "Invalid folder path \"{raw}\": empty path segments are not allowed."
            ));
        }
        if component == ".." {
            return Err(format!(
                "Invalid folder path \"{raw}\": path traversal is not allowed."
            ));
        }
        if component == "." {
            return Err(format!(
                "Invalid folder path \"{raw}\": current-directory segments are not allowed."
            ));
        }
        if component.starts_with('.') {
            return Err(format!(
                "Invalid folder path \"{raw}\": hidden folders are not supported."
            ));
        }
        components.push(component);
    }

    Ok(components.join("/"))
}

/// Resolve an untrusted parent directory against the canonical workspace root.
///
/// The directory must already exist and canonicalize to a descendant of the
/// root, so symlinks that leave the workspace are rejected. The returned
/// absolute path is canonical and safe to join a validated child name onto.
pub fn resolve_parent_dir(root: &Path, raw: &str) -> Result<ResolvedDirectory, String> {
    let relative = validate_parent_path(raw)?;
    let root = canonical_workspace_root(root)?;
    let candidate = if relative.is_empty() {
        root.clone()
    } else {
        root.join(&relative)
    };
    // Canonicalize with the same verbatim-prefix handling the root uses: a raw
    // `fs::canonicalize` returns `\\?\D:\test`, which can never satisfy
    // `starts_with(&root)` where the root is the ordinary `D:\test`.
    let absolute = canonicalize(&candidate).map_err(|_| {
        format!(
            "Folder {} does not exist in the active workspace.",
            describe_folder(&relative)
        )
    })?;

    if !absolute.starts_with(&root) {
        return Err(format!(
            "Access denied for folder {}: path resolves outside the workspace.",
            describe_folder(&relative)
        ));
    }
    if !absolute.is_dir() {
        return Err(format!(
            "Folder {} is not a folder.",
            describe_folder(&relative)
        ));
    }

    Ok(ResolvedDirectory { relative, absolute })
}

/// Validate a single new folder name (a single path segment).
pub fn validate_folder_name(name: &str) -> Result<(), String> {
    validate_entry_name(name)
}

/// Validate a single new note file name, including its Markdown extension.
pub fn validate_note_file_name(name: &str) -> Result<(), String> {
    validate_entry_name(name)?;
    if !is_markdown_path(Path::new(name)) {
        return Err(format!(
            "Invalid note name \"{name}\": only .md and .markdown files are supported."
        ));
    }
    Ok(())
}

fn validate_entry_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("Name is empty.".to_string());
    }
    if name.len() > MAX_ENTRY_NAME_BYTES {
        return Err(format!(
            "Name \"{name}\" is too long: at most {MAX_ENTRY_NAME_BYTES} bytes are allowed."
        ));
    }
    if name.contains('/') || name.contains('\\') {
        return Err(format!(
            "Invalid name \"{name}\": path separators are not allowed."
        ));
    }
    if name.contains('\0') {
        return Err(format!(
            "Invalid name \"{name}\": it contains an invalid character."
        ));
    }
    if name == "." || name == ".." {
        return Err(format!(
            "Invalid name \"{name}\": current-directory and parent-directory names are not allowed."
        ));
    }
    if name.starts_with('.') {
        return Err(format!(
            "Invalid name \"{name}\": names starting with a dot are not allowed."
        ));
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Err(format!(
            "Invalid name \"{name}\": names must not end with a dot or a space."
        ));
    }
    if name.chars().any(char::is_control) {
        return Err(format!(
            "Invalid name \"{name}\": control characters are not allowed."
        ));
    }
    if is_reserved_windows_name(name) {
        return Err(format!(
            "Invalid name \"{name}\": this is a reserved device name on Windows."
        ));
    }
    Ok(())
}

fn is_reserved_windows_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    WINDOWS_RESERVED_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
}

/// Join an already-validated parent path and child name with a forward slash.
pub fn join_relative(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

/// Human-readable description of a workspace-relative folder.
pub fn describe_folder(relative: &str) -> String {
    if relative.is_empty() {
        "the workspace root".to_string()
    } else {
        format!("\"{relative}\"")
    }
}

/// Reject a creation or rename target that already exists.
///
/// `symlink_metadata` is used so broken symlinks also count as existing rather
/// than silently being overwritten.
pub fn ensure_vacant(target: &Path, name: &str, parent_relative: &str) -> Result<(), String> {
    if fs::symlink_metadata(target).is_ok() {
        return Err(format!(
            "\"{name}\" already exists in {}.",
            describe_folder(parent_relative)
        ));
    }
    Ok(())
}

/// Validate that an untrusted workspace path exists and is a directory, then
/// return its canonical form.
pub fn verify_workspace_dir(path: &Path) -> Result<PathBuf, String> {
    if path.as_os_str().is_empty() {
        return Err("Workspace path is empty.".to_string());
    }
    let display = path.display();
    // A folder is chosen through an absolute path. A bare relative name such as
    // `test` would otherwise resolve against the process working directory, which
    // silently points at some unrelated folder (or, worse, an attacker-controlled
    // one) instead of failing loudly.
    if !path.is_absolute() {
        return Err(format!(
            "Workspace path \"{display}\" is not absolute; choose the folder again \
             from the folder picker."
        ));
    }
    let metadata = fs::metadata(path).map_err(|error| {
        format!("Workspace folder \"{display}\" does not exist or cannot be read: {error}")
    })?;
    if !metadata.is_dir() {
        return Err(format!("Workspace path \"{display}\" is not a folder."));
    }
    canonicalize(path)
        .map_err(|error| format!("Workspace folder \"{display}\" could not be resolved: {error}"))
}

/// Canonicalize an already-trusted workspace root and verify it is a folder.
pub fn canonical_workspace_root(root: &Path) -> Result<PathBuf, String> {
    let canonical = canonicalize(root).map_err(|error| {
        format!(
            "Workspace folder \"{}\" is not accessible: {error} (absolute={}, exists={})",
            root.display(),
            root.is_absolute(),
            root.exists(),
        )
    })?;
    if !canonical.is_dir() {
        return Err(format!(
            "Workspace path \"{}\" is not a folder.",
            root.display()
        ));
    }
    Ok(canonical)
}

/// Canonicalize a path without ever treating the verbatim prefix as part of the
/// input path.
///
/// Windows directory enumerators (`CreateDirectoryW`, `GetFullPathNameW`) return
/// verbatim paths such as `\\?\D:\test`. Rust keeps that prefix in the returned
/// `PathBuf`, because the verbatim prefix cannot be reconstructed from a lossy
/// path losslessly. If the `\\?\` prefix arrives back at [`fs::canonicalize`],
/// std expands it *as a relative path* relative to the current directory: it
/// asks `GetFullPathNameW` to resolve `\\?\D:\test`, receives back
/// `\\?\D:\test` with the prefix duplicated to `\\?\?\D:\test`, and every later
/// `CreateFileW` on that path fails with `ERROR_INVALID_PARAMETER` (os error 87).
/// This happens on every Windows folder, including short ones such as `D:\test`.
///
/// Converting to an ordinary path first lets std expand a relative root
/// normally, then the verbatim prefix is stripped again. Only `\\?\C:\...`
/// (verbatim disk) is simplified: it is equivalent to `C:\...` when no component
/// needs verbatim-only semantics (long names, reserved device names, trailing
/// dots), and those cases keep the prefix so the path stays unambiguous.
fn canonicalize(path: &Path) -> io::Result<PathBuf> {
    let canonical = fs::canonicalize(path)?;
    Ok(simplify_verbatim(&canonical).unwrap_or(canonical))
}

/// Return the ordinary (non-verbatim) form of a canonical path, or `None` when
/// the path must stay verbatim to remain unambiguous.
fn simplify_verbatim(canonical: &Path) -> Option<PathBuf> {
    if !is_simplifiable_verbatim(canonical) {
        return None;
    }
    let stripped: &Path = canonical.to_str()?.get(4..)?.as_ref();
    // A stripped path is only safe when it is a plain absolute disk path whose
    // every component round-trips through the Win32 path parser unchanged.
    if !stripped.is_absolute() {
        return None;
    }
    // Rebuild the path from its components. The drive prefix and root directory
    // must be kept: pushing them onto an empty buffer is what makes the result
    // absolute again. Dropping them would turn `D:\test` into the relative
    // `test`, which the rest of the app then resolves against the CWD.
    let mut ordinary = PathBuf::new();
    for component in stripped.components() {
        match component {
            std::path::Component::Prefix(prefix)
                if matches!(prefix.kind(), std::path::Prefix::Disk(_)) =>
            {
                ordinary.push(component.as_os_str());
            }
            std::path::Component::RootDir => ordinary.push(std::path::MAIN_SEPARATOR.to_string()),
            std::path::Component::Normal(name) if is_verbatim_safe_component(name.to_str()?) => {
                ordinary.push(name);
            }
            _ => return None,
        }
    }
    // Guard against a rebuild that silently lost its root.
    if !ordinary.is_absolute() {
        return None;
    }
    Some(ordinary)
}

/// Whether `path` starts with the `\\?\` verbatim prefix.
fn is_simplifiable_verbatim(path: &Path) -> bool {
    #[cfg(windows)]
    {
        matches!(
            path.components().next(),
            Some(std::path::Component::Prefix(prefix))
                if matches!(prefix.kind(), std::path::Prefix::VerbatimDisk(_))
        )
    }
    #[cfg(not(windows))]
    {
        // Non-Windows platforms never produce verbatim prefixes; there is nothing
        // to simplify and std's `Prefix` has no disk variants to inspect.
        let _ = path;
        false
    }
}

/// Whether a path component is equivalent in verbatim and ordinary form.
///
/// Verbatim paths skip the Win32 legacy translations (short names, trailing
/// space/dot trimming, reserved device names, alternate data streams), so
/// components relying on any of them must keep their prefix.
fn is_verbatim_safe_component(name: &str) -> bool {
    if name.is_empty() || name.len() > 255 {
        return false;
    }
    if name.contains(':') {
        return false;
    }
    if name.ends_with(' ') || name.ends_with('.') {
        return false;
    }
    if name.chars().any(|c| (c as u32) < 32) {
        return false;
    }
    if name
        .chars()
        .any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
    {
        return false;
    }
    let trimmed = name.trim_end_matches([' ', '.']);
    let stem = trimmed.split('.').next().unwrap_or(trimmed);
    !WINDOWS_RESERVED_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
}

/// A note path that has passed validation and descendant checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedNote {
    /// Normalized path relative to the workspace root, using forward slashes.
    pub relative: String,
    /// Canonical filesystem path of the note.
    pub absolute: PathBuf,
}

/// Resolve a frontend-supplied relative note path against the workspace root.
///
/// The file must exist, be a Markdown file, and canonicalize to a descendant of
/// the canonical workspace root. Symlinks that escape the workspace are
/// therefore rejected.
pub fn resolve_note(root: &Path, raw: &str) -> Result<ResolvedNote, String> {
    let relative = validate_relative_path(raw)?;
    let root = canonical_workspace_root(root)?;
    let candidate = root.join(Path::new(&relative));
    // Same normalization as the root, or `starts_with` would compare a verbatim
    // `\\?\D:\test\note.md` against the ordinary `D:\test` and always fail.
    let absolute = canonicalize(&candidate)
        .map_err(|_| format!("Note \"{relative}\" does not exist in the active workspace."))?;

    if absolute == root || !absolute.starts_with(&root) {
        return Err(format!(
            "Access denied for note \"{relative}\": path resolves outside the workspace."
        ));
    }
    if !absolute.is_file() {
        return Err(format!("Note \"{relative}\" is not a file."));
    }
    if !is_markdown_path(&absolute) {
        return Err(format!(
            "Invalid note path \"{relative}\": only .md and .markdown files are supported."
        ));
    }

    Ok(ResolvedNote { relative, absolute })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TestDir;

    #[test]
    fn rejects_path_traversal_and_non_relative_paths() {
        let invalid = [
            "",
            "../outside.md",
            "notes/../../outside.md",
            "notes/../outside.md",
            "./note.md",
            "/etc/passwd.md",
            "//server/share/note.md",
            "C:/notes/note.md",
            "C:\\notes\\note.md",
            "\\\\server\\share\\note.md",
            "notes\\note.md",
            "notes//note.md",
            "notes/",
        ];
        for raw in invalid {
            assert!(
                validate_relative_path(raw).is_err(),
                "expected rejection for {raw:?}"
            );
        }
    }

    #[test]
    fn rejects_non_markdown_extensions() {
        for raw in [
            "note.txt",
            "note",
            "note.md.txt",
            "note.MDX",
            "notes/photo.png",
        ] {
            assert!(
                validate_relative_path(raw).is_err(),
                "expected extension rejection for {raw:?}"
            );
        }
        assert_eq!(
            validate_relative_path("notes/Launch.MD").unwrap(),
            "notes/Launch.MD"
        );
        assert_eq!(
            validate_relative_path("notes/long.markdown").unwrap(),
            "notes/long.markdown"
        );
        assert_eq!(
            validate_relative_path("notes/part.one.md").unwrap(),
            "notes/part.one.md"
        );
        assert!(is_markdown_path(Path::new("NOTE.Md")));
        assert!(!is_markdown_path(Path::new("NOTE.md.bak")));
    }

    #[test]
    fn resolves_notes_inside_the_workspace_only() {
        let workspace = TestDir::new("security");
        let inside = workspace.write("notes/inside.md", "inside");
        let outside = TestDir::new("security-outside");
        let outside_file = outside.write("secret.md", "secret");

        let resolved = resolve_note(workspace.path(), "notes/inside.md").unwrap();
        assert_eq!(resolved.relative, "notes/inside.md");
        assert_eq!(resolved.absolute, fs::canonicalize(inside).unwrap());

        assert!(resolve_note(workspace.path(), "../secret.md").is_err());
        assert!(resolve_note(workspace.path(), &outside_file.to_string_lossy()).is_err());
        assert!(resolve_note(workspace.path(), "notes/missing.md").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_escaping_the_workspace() {
        use std::os::unix::fs::symlink;

        let workspace = TestDir::new("security-symlink");
        workspace.write("inside.md", "inside");
        let outside = TestDir::new("security-symlink-outside");
        let secret = outside.write("secret.md", "secret");

        let escape = workspace.path().join("escape.md");
        symlink(&secret, &escape).unwrap();
        let error = resolve_note(workspace.path(), "escape.md").unwrap_err();
        assert!(error.contains("outside the workspace"), "{error}");

        // A symlink that stays inside the workspace is not an escape.
        let alias = workspace.path().join("alias.md");
        symlink(workspace.path().join("inside.md"), &alias).unwrap();
        let resolved = resolve_note(workspace.path(), "alias.md").unwrap();
        assert_eq!(resolved.relative, "alias.md");
    }

    #[test]
    fn validates_parent_folder_requests() {
        for invalid in [
            "/etc",
            "..",
            "../outside",
            "notes/../outside",
            "notes/..",
            "./notes",
            "notes/.",
            "notes//nested",
            "notes/",
            ".hidden",
            "notes/.hidden",
            "notes\\nested",
            "C:/notes",
            "notes\0",
        ] {
            assert!(
                validate_parent_path(invalid).is_err(),
                "expected parent rejection for {invalid:?}"
            );
        }

        assert_eq!(validate_parent_path("").unwrap(), "");
        assert_eq!(validate_parent_path("notes").unwrap(), "notes");
        assert_eq!(validate_parent_path("a/b/c").unwrap(), "a/b/c");
    }

    #[test]
    fn resolves_existing_parent_folders_inside_the_workspace() {
        let workspace = TestDir::new("security-parent");
        workspace.write("notes/nested/inside.md", "inside");
        let root = fs::canonicalize(workspace.path()).unwrap();

        let root_dir = resolve_parent_dir(workspace.path(), "").unwrap();
        assert_eq!(root_dir.relative, "");
        assert_eq!(root_dir.absolute, root);

        let nested = resolve_parent_dir(workspace.path(), "notes/nested").unwrap();
        assert_eq!(nested.relative, "notes/nested");
        assert_eq!(nested.absolute, root.join("notes/nested"));

        assert!(resolve_parent_dir(workspace.path(), "notes/missing").is_err());
        assert!(resolve_parent_dir(workspace.path(), "../outside").is_err());
        assert!(resolve_parent_dir(workspace.path(), ".hidden").is_err());
    }

    #[test]
    fn parent_and_note_resolution_agree_with_the_root_form() {
        // Regression for "Access denied ... path resolves outside the
        // workspace" when creating notes or folders. Every resolved path must be
        // produced by the same normalization as the root; a raw
        // `fs::canonicalize` yields `\\?\D:\test` on Windows and can never be a
        // descendant of the simplified `D:\test`.
        let workspace = TestDir::new("security-form");
        workspace.write("notes/inside.md", "inside");

        let root = canonical_workspace_root(workspace.path()).unwrap();

        // An existing parent must be reported inside the workspace, including
        // the root itself used by "new note / new folder at top level".
        for parent in ["", "notes"] {
            let resolved = resolve_parent_dir(workspace.path(), parent).unwrap();
            assert!(
                resolved.absolute.starts_with(&root),
                "parent {parent:?} resolved to {} which is not under {}",
                resolved.absolute.display(),
                root.display()
            );
        }

        // The same must hold for notes, which use the sibling resolver.
        let note = resolve_note(workspace.path(), "notes/inside.md").unwrap();
        assert!(
            note.absolute.starts_with(&root),
            "note resolved to {} which is not under {}",
            note.absolute.display(),
            root.display()
        );

        // A note created at the root joins onto the resolved root, so the forms
        // must match exactly rather than only by prefix.
        let fresh = resolve_parent_dir(workspace.path(), "").unwrap();
        assert_eq!(fresh.absolute, root);
    }

    #[cfg(unix)]
    #[test]
    fn parent_resolution_rejects_symlink_escapes() {
        use std::os::unix::fs::symlink;

        let workspace = TestDir::new("security-parent-symlink");
        let outside = TestDir::new("security-parent-symlink-outside");
        symlink(outside.path(), workspace.path().join("escape")).unwrap();

        assert!(resolve_parent_dir(workspace.path(), "escape").is_err());
    }

    #[test]
    fn validates_new_entry_names() {
        for valid in [
            "note.md",
            "NOTE.MD",
            "long.markdown",
            "part.one.md",
            "folder",
            "folder with space",
            "folder.with.dots",
            "日本語.md",
        ] {
            validate_entry_name(valid).unwrap_or_else(|error| panic!("{valid:?}: {error}"));
        }
        validate_folder_name("CON0").unwrap();
        validate_folder_name("COM10").unwrap();

        for invalid in [
            "",
            ".",
            "..",
            ".hidden",
            ".hidden.md",
            "a/b",
            "a/b.md",
            "a\\b",
            "a\\b.md",
            "trailing.",
            "trailing ",
            "note.md.",
            "note.md ",
            "note\0.md",
            "CON",
            "con",
            "con.md",
            "PRN",
            "AUX",
            "NUL",
            "NUL.md",
            "COM1",
            "com9.md",
            "LPT1.md",
            "lpt9",
        ] {
            assert!(
                validate_entry_name(invalid).is_err(),
                "expected name rejection for {invalid:?}"
            );
        }

        let too_long = "a".repeat(MAX_ENTRY_NAME_BYTES + 1);
        assert!(validate_entry_name(&too_long).is_err());
        let longest = "a".repeat(MAX_ENTRY_NAME_BYTES);
        validate_entry_name(&longest).unwrap();

        // Only Markdown note names require a Markdown extension; folder names
        // do not.
        validate_note_file_name("note.md").unwrap();
        validate_note_file_name("note.MARKDOWN").unwrap();
        for invalid in ["folder", "note.txt", "note.md.bak", "note.MDX"] {
            assert!(
                validate_note_file_name(invalid).is_err(),
                "expected note name rejection for {invalid:?}"
            );
        }
    }

    #[test]
    fn rejects_relative_workspace_paths_instead_of_resolving_them() {
        // A bare name would resolve against the process CWD. Even when such a
        // directory exists, it must be refused so the app never opens a folder the
        // user did not pick.
        let error = verify_workspace_dir(Path::new("test")).unwrap_err();
        assert!(error.contains("not absolute"), "{error}");

        let workspace = TestDir::new("relative-guard");
        // `""` is the other failing shape: it has no path at all.
        assert!(verify_workspace_dir(Path::new("")).is_err());

        // Absolute paths keep working.
        verify_workspace_dir(workspace.path()).unwrap();
    }

    #[test]
    fn joins_and_describes_relative_paths() {
        assert_eq!(join_relative("", "note.md"), "note.md");
        assert_eq!(join_relative("notes", "note.md"), "notes/note.md");
        assert_eq!(join_relative("a/b", "c"), "a/b/c");
        assert_eq!(describe_folder(""), "the workspace root");
        assert_eq!(describe_folder("notes"), "\"notes\"");
    }

    #[test]
    fn canonicalize_returns_paths_whose_prefix_is_not_doubled() {
        let workspace = TestDir::new("canonical");
        workspace.write("notes/inside.md", "inside");
        let root = canonicalize(workspace.path()).unwrap();

        // The canonical form must be usable as a path: canonicalizing it again
        // must be a no-op. On Windows this is what fails when the `\\?\` prefix
        // leaks back into `fs::canonicalize` and gets expanded as a relative path
        // into `\\?\?\D:\...`.
        assert_eq!(canonicalize(&root).unwrap(), root);
        assert_eq!(canonical_workspace_root(workspace.path()).unwrap(), root);

        // A root that already carries a verbatim prefix must normalize the same way
        // as an ordinary one, so `\\?\D:\test` and `D:\test` are the same vault.
        #[cfg(windows)]
        {
            let verbatim = PathBuf::from(r"\\?\").join(root.as_os_str());
            assert_eq!(canonicalize(&verbatim).unwrap(), root);
            assert_eq!(canonical_workspace_root(&verbatim).unwrap(), root);

            let normalized: String = root.to_string_lossy().into_owned();
            assert!(
                !normalized.starts_with(r"\\?\"),
                "canonical workspace roots must be ordinary paths: {normalized}"
            );
        }
        #[cfg(not(windows))]
        {
            let normalized = root.to_string_lossy();
            assert!(!normalized.contains(r"\\?\\?"), "{normalized}");
        }
    }

    #[test]
    fn verbatim_paths_do_not_bypass_the_workspace_descendant_check() {
        let workspace = TestDir::new("verbatim-descendant");
        workspace.write("inside.md", "inside");

        let root = canonicalize(workspace.path()).unwrap();

        // Only Windows gives `\\?\D:\...` absolute-path meaning. There, joining it
        // must not replace the root, because a root-carrying candidate would let a
        // crafted name resolve outside the workspace past the `starts_with` check.
        // On Unix it is an ordinary relative file name with nothing to escape.
        #[cfg(windows)]
        {
            let candidate = Path::new(r"\\?\D:\outside.md");
            assert!(candidate.is_absolute());
            assert!(!root.join(candidate).starts_with(&root));

            // A verbatim-prefixed *relative* operand joins as one extra segment
            // instead of silently replacing the root.
            let escaped: PathBuf = root.join(r"\\?\D:\outside\..\outside.md");
            assert_eq!(escaped.components().count(), root.components().count() + 1);
            assert!(escaped.starts_with(&root));
        }
        #[cfg(not(windows))]
        {
            // The backslash-led literal is deliberate: on Unix it is a regular
            // relative name, so there is no separator semantics to trigger.
            #[allow(clippy::join_absolute_paths)]
            let joined = root.join(r"\\?\D:\outside.md");
            assert!(joined.starts_with(&root));
            assert_eq!(joined.components().count(), root.components().count() + 1);
        }
    }

    #[test]
    fn simplified_verbatim_paths_keep_their_drive_and_root() {
        // Regression: the rebuild used to drop the `Prefix` and `RootDir`
        // components, turning `\\?\D:\test` into the relative `test`. A relative
        // result made the app inspect an unrelated folder under the CWD.
        let canonical = Path::new(r"\\?\D:\test");

        let simplified = simplify_verbatim(canonical);

        // Only assert the shape that the Windows-only branch can produce; the
        // helper deliberately returns `None` elsewhere.
        if let Some(path) = simplified {
            assert!(path.is_absolute(), "lost its root: {}", path.display());
            let components: Vec<_> = path.components().collect();
            assert_eq!(components.len(), 2, "{}", path.display());
            assert!(matches!(
                components[0],
                std::path::Component::Prefix(_) | std::path::Component::RootDir
            ));
        }

        // The unconditional invariant: simplification never yields a path that
        // differs from its input by losing the leading root.
        let paired = Path::new(r"\\?\C:\Users\note");
        if let Some(path) = simplify_verbatim(paired) {
            assert!(path.is_absolute(), "lost its root: {}", path.display());
        }
    }

    #[test]
    fn verbatim_components_that_change_meaning_are_not_simplified() {
        // Restrictive only: these namespaces must never be reduced to ordinary
        // Win32 paths, because the Win32 parser would reinterpret them.
        for name in [
            "CON",
            "con.txt",
            "NUL",
            "COM1",
            "trailing.",
            "trailing ",
            "stream:ads",
            "a:b",
            "",
        ] {
            assert!(
                !is_verbatim_safe_component(name),
                "expected {name:?} to keep its verbatim prefix"
            );
        }
        for name in ["notes", "test", "a.b.md", "folder with space", "日本語"] {
            assert!(
                is_verbatim_safe_component(name),
                "expected {name:?} to be safely simplifiable"
            );
        }
    }
}
