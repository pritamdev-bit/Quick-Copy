use crate::{Progress, win};
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    fs::{self, Metadata},
    io::{self, ErrorKind},
    os::windows::fs::MetadataExt,
    path::{Component, Path, PathBuf, Prefix},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_ENCRYPTED, FILE_ATTRIBUTE_OFFLINE,
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_REPARSE_POINT,
};

pub fn unsupported(meta: &Metadata) -> Option<&'static str> {
    unsupported_flags(meta.file_attributes())
}

pub(crate) fn unsupported_flags(flags: u32) -> Option<&'static str> {
    if flags & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        Some("reparse point")
    } else if flags & FILE_ATTRIBUTE_ENCRYPTED != 0 {
        Some("encrypted")
    } else if flags
        & (FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
        != 0
    {
        Some("offline or cloud placeholder")
    } else {
        None
    }
}

pub fn validate_name(name: &OsStr) -> io::Result<()> {
    let text = name.to_string_lossy();
    let stem = text
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || (stem.starts_with("COM") || stem.starts_with("LPT"))
        && matches!(
            &stem[3..],
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
        );
    if reserved
        || text.ends_with([' ', '.'])
        || text.contains([':', '*', '?', '"', '<', '>', '|', '/', '\\'])
        || text.chars().any(|c| c < ' ')
    {
        return Err(io::Error::other(format!(
            "ambiguous Windows name: {name:?}"
        )));
    }
    Ok(())
}

fn absolute(input: &Path) -> io::Result<PathBuf> {
    if input.as_os_str().is_empty() || (input.has_root() && !input.is_absolute()) {
        return Err(io::Error::other("expected a local path"));
    }
    for component in input.components() {
        match component {
            Component::Prefix(prefix)
                if input.is_absolute() && matches!(prefix.kind(), Prefix::Disk(_)) => {}
            Component::Normal(name) => validate_name(name)?,
            Component::CurDir | Component::RootDir => (),
            _ => {
                return Err(io::Error::other(
                    "use a local path without '..', drive-relative or device prefixes",
                ));
            }
        }
    }
    let full = std::path::absolute(input)?;
    let mut parts = full.components();
    if !matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_))) {
        return Err(io::Error::other("expected a local drive"));
    }
    let root: PathBuf = full.components().take(2).collect();
    win::require_local_ntfs(&root)?;
    let mut verbatim = OsString::from(r"\\?\");
    verbatim.push(full);
    Ok(PathBuf::from(verbatim))
}

pub fn lookup(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Attribute-only unsupported check for a path that must exist. Unlike
/// `symlink_metadata`, this does not open the file or follow a reparse point.
pub fn unsupported_path(path: &Path) -> io::Result<Option<&'static str>> {
    match win::attributes(path)? {
        Some(flags) => Ok(unsupported_flags(flags)),
        None => Err(io::Error::new(
            ErrorKind::NotFound,
            format!("path not found: {}", path.display()),
        )),
    }
}

// Inspect parents in order, before opening their children. Only trusted local
// trees are supported: path checks cannot exclude a hostile concurrent swap.
fn existing_dir(path: &Path) -> io::Result<&Path> {
    let mut current = None;
    let chain: Vec<_> = path.ancestors().collect();
    for dir in chain.into_iter().rev().filter(|p| p.has_root()) {
        let Some(flags) = win::attributes(dir)? else {
            break;
        };
        if flags & FILE_ATTRIBUTE_DIRECTORY == 0 || unsupported_flags(flags).is_some() {
            return Err(io::Error::other(format!(
                "unsupported directory: {}",
                dir.display()
            )));
        }
        current = Some(dir);
    }
    current.ok_or_else(|| io::Error::other("drive root inaccessible"))
}

pub fn check_dir(path: &Path) -> io::Result<win::Id> {
    if existing_dir(path)? != path {
        return Err(io::Error::new(
            ErrorKind::NotFound,
            format!("directory missing: {}", path.display()),
        ));
    }
    win::id(path)
}

/// Lightweight recheck for a directory already validated by `check_dir`:
/// the resolved directory must still have the same file ID. Replacing the
/// directory or redirecting an ancestor to another directory changes the
/// resolved ID; a reparse point at the directory itself opens as itself under
/// OPEN_REPARSE_POINT and also fails the comparison.
pub fn check_dir_id(path: &Path, expected: win::Id) -> io::Result<()> {
    if win::id(path)? != expected {
        return Err(io::Error::other(format!(
            "directory changed: {}",
            path.display()
        )));
    }
    Ok(())
}

pub fn create_dirs(path: &Path, progress: &Progress) -> io::Result<()> {
    let existing = existing_dir(path)?;
    let mut dir = existing.to_owned();
    let mut dir_id = check_dir(&dir)?;
    for part in path
        .strip_prefix(existing)
        .map_err(io::Error::other)?
        .components()
    {
        check_dir_id(&dir, dir_id)?;
        dir.push(part);
        progress.check()?;
        if let Err(e) = fs::create_dir(&dir)
            && e.kind() != ErrorKind::AlreadyExists
        {
            return Err(e);
        }
        let flags = win::attributes(&dir)?.ok_or_else(|| {
            io::Error::new(
                ErrorKind::NotFound,
                format!("directory missing: {}", dir.display()),
            )
        })?;
        if flags & FILE_ATTRIBUTE_DIRECTORY == 0 || unsupported_flags(flags).is_some() {
            return Err(io::Error::other(format!(
                "unsupported directory: {}",
                dir.display()
            )));
        }
        dir_id = win::id(&dir)?;
    }
    check_dir_id(&dir, dir_id)?;
    Ok(())
}

fn contains_id(dir: &Path, id: win::Id) -> io::Result<bool> {
    for ancestor in dir.ancestors().filter(|p| p.has_root()) {
        if win::id(ancestor)? == id {
            return Ok(true);
        }
    }
    Ok(false)
}

pub struct Roots {
    pub source: PathBuf,
    pub destination: PathBuf,
    pub directory: bool,
}

/// Existing file or folder approved through a native picker.
#[derive(Clone)]
pub struct Selection {
    pub(crate) path: PathBuf,
    pub(crate) directory: bool,
    id: win::Id,
}

impl Selection {
    pub fn new(path: PathBuf, directory: bool) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(io::Error::other("choose an absolute local path"));
        }
        let full = absolute(&path)?;
        if let Some(parent) = full.parent().filter(|p| p.has_root()) {
            check_dir(parent)?;
        }
        let meta = fs::symlink_metadata(&full)?;
        if let Some(reason) = unsupported(&meta) {
            return Err(io::Error::other(format!("unsupported selection: {reason}")));
        }
        if directory != meta.is_dir() || (!directory && !meta.is_file()) {
            return Err(io::Error::other("selection has the wrong type"));
        }
        Ok(Self {
            path,
            directory,
            id: win::id(&full)?,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_directory(&self) -> bool {
        self.directory
    }

    pub(crate) fn check(&self, full: &Path, directory: bool) -> io::Result<()> {
        if self.directory != directory || win::id(full)? != self.id {
            return Err(io::Error::other(format!(
                "Selection changed. Choose '{}' again.",
                self.path.display()
            )));
        }
        Ok(())
    }
}

// Compare resolved ancestors plus any missing suffix before creating the log folder.
// A conservative case-insensitive comparison also covers new output directories.
fn resolved_key(path: &Path) -> io::Result<PathBuf> {
    let parent = existing_dir(path)?;
    let full = fs::canonicalize(parent)?.join(path.strip_prefix(parent).map_err(io::Error::other)?);
    Ok(PathBuf::from(full.to_string_lossy().to_uppercase()))
}

pub fn report_dir(src: &Path, dst: &Path, requested: &Path, job: &Progress) -> io::Result<PathBuf> {
    let roots = validate(src, dst)?;
    let dir = absolute(requested)?;
    let report = resolved_key(&dir)?;
    let output = resolved_key(&roots.destination)?;
    let input = if roots.directory {
        resolved_key(&roots.source)?
    } else {
        PathBuf::from(
            fs::canonicalize(&roots.source)?
                .to_string_lossy()
                .to_uppercase(),
        )
    };
    for tree in [input, output] {
        if report.starts_with(&tree) || tree.starts_with(&report) {
            return Err(io::Error::other("report folder overlaps a copy path"));
        }
    }
    create_dirs(&dir, job)?;
    Ok(dir)
}

fn source_key(root: &Roots) -> io::Result<PathBuf> {
    if root.directory {
        resolved_key(&root.source)
    } else {
        Ok(PathBuf::from(
            fs::canonicalize(&root.source)?
                .to_string_lossy()
                .to_uppercase(),
        ))
    }
}

fn target_key(path: &Path) -> io::Result<PathBuf> {
    match lookup(path)? {
        Some(meta) if meta.is_file() => Ok(PathBuf::from(
            fs::canonicalize(path)?.to_string_lossy().to_uppercase(),
        )),
        Some(meta) if meta.is_dir() => resolved_key(path),
        Some(_) => Err(io::Error::other(format!(
            "unsupported destination entry: {}",
            path.display()
        ))),
        None => resolved_key(path),
    }
}

fn trees_intersect(a: &Path, a_dir: bool, b: &Path, b_dir: bool) -> bool {
    a == b || (a_dir && b.starts_with(a)) || (b_dir && a.starts_with(b))
}

pub struct Paste {
    pub destination: PathBuf,
    pub roots: Vec<Roots>,
    targets: Vec<PathBuf>,
    ids: Vec<win::Id>,
    destination_id: win::Id,
}

impl Paste {
    pub fn sources(&self) -> impl Iterator<Item = &Path> {
        self.roots.iter().map(|root| root.source.as_path())
    }

    pub(crate) fn recheck(&self, other: &Self) -> io::Result<()> {
        let same_roots = self.roots.len() == other.roots.len()
            && self.roots.iter().zip(&other.roots).all(|(a, b)| {
                a.source == b.source && a.destination == b.destination && a.directory == b.directory
            });
        if self.destination != other.destination
            || self.destination_id != other.destination_id
            || self.targets != other.targets
            || self.ids != other.ids
            || !same_roots
        {
            return Err(io::Error::other(
                "paste items changed after scanning; no files were written",
            ));
        }
        Ok(())
    }
}

/// Preflight a clipboard-style paste: each top-level item keeps its name under
/// an existing trusted folder. Any unsafe item rejects the whole paste before writes.
pub fn validate_paste(items: &[PathBuf], destination: &Path) -> io::Result<Paste> {
    if items.is_empty() {
        return Err(io::Error::other("No items to paste"));
    }
    let destination_full = absolute(destination).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("Invalid destination '{}': {err}", destination.display()),
        )
    })?;
    let destination_id = check_dir(&destination_full).map_err(|err| {
        if err.kind() == ErrorKind::NotFound {
            io::Error::new(
                ErrorKind::NotFound,
                format!("Destination folder not found: '{}'", destination.display()),
            )
        } else {
            io::Error::new(
                err.kind(),
                format!("Cannot use destination '{}': {err}", destination.display()),
            )
        }
    })?;
    let mut roots = Vec::with_capacity(items.len());
    let mut targets = Vec::with_capacity(items.len());
    let mut names = HashSet::new();
    for input in items {
        let source = absolute(input).map_err(|err| {
            io::Error::new(
                err.kind(),
                format!("Invalid item '{}': {err}", input.display()),
            )
        })?;
        let source_error = |err: io::Error| {
            let message = if err.kind() == ErrorKind::NotFound {
                format!("Paste item not found: '{}'", input.display())
            } else {
                format!("Cannot access paste item '{}': {err}", input.display())
            };
            io::Error::new(err.kind(), message)
        };
        if let Some(parent) = source.parent().filter(|p| p.has_root()) {
            check_dir(parent).map_err(source_error)?;
        }
        let meta = fs::symlink_metadata(&source).map_err(source_error)?;
        if let Some(reason) = unsupported(&meta) {
            return Err(io::Error::other(format!(
                "Unsupported paste item '{}': {reason}",
                input.display()
            )));
        }
        if !meta.is_dir() && !meta.is_file() {
            return Err(io::Error::other(format!(
                "Unsupported paste item '{}': only regular files and folders can be pasted",
                input.display()
            )));
        }
        let name = source
            .file_name()
            .ok_or_else(|| io::Error::other(format!("Invalid item '{}'", input.display())))?;
        validate_name(name)?;
        if !names.insert(name.to_string_lossy().to_uppercase()) {
            return Err(io::Error::other(format!(
                "Multiple items would be pasted as '{}'",
                name.to_string_lossy()
            )));
        }
        let target = destination_full.join(name);
        if let Some(existing) = lookup(&target)? {
            if meta.is_dir() != existing.is_dir() {
                return Err(io::Error::other(format!(
                    "Cannot paste '{}': incompatible destination {}",
                    input.display(),
                    target.display()
                )));
            }
            if let Some(reason) = unsupported(&existing) {
                return Err(io::Error::other(format!(
                    "Cannot paste '{}': destination {} is {reason}",
                    input.display(),
                    target.display()
                )));
            }
            if !meta.is_dir() && !existing.is_file() {
                return Err(io::Error::other(format!(
                    "Cannot paste '{}': unsupported destination {}",
                    input.display(),
                    target.display()
                )));
            }
        }
        let raw_target = destination.join(name);
        let roots_for_item = if meta.is_dir() {
            validate(input, &raw_target)
        } else {
            validate(input, destination)
        }
        .map_err(|err| {
            io::Error::new(
                err.kind(),
                format!("Cannot paste '{}': {err}", input.display()),
            )
        })?;
        roots.push(roots_for_item);
        targets.push(target);
    }
    let mut source_keys = Vec::with_capacity(roots.len());
    let mut target_keys = Vec::with_capacity(roots.len());
    for (root, target) in roots.iter().zip(&targets) {
        source_keys.push(source_key(root)?);
        target_keys.push(target_key(target)?);
    }
    for (i, root) in roots.iter().enumerate() {
        for (j, other) in roots.iter().enumerate() {
            if trees_intersect(
                &source_keys[i],
                root.directory,
                &target_keys[j],
                other.directory,
            ) {
                return Err(io::Error::other(format!(
                    "Paste items overlap '{}' and destination '{}'",
                    root.source.display(),
                    targets[j].display()
                )));
            }
        }
    }
    let mut ids = Vec::with_capacity(roots.len());
    for root in &roots {
        ids.push(win::id(&root.source)?);
    }
    Ok(Paste {
        destination: destination_full,
        roots,
        targets,
        ids,
        destination_id,
    })
}

pub fn paste_report_dir(plan: &Paste, requested: &Path, job: &Progress) -> io::Result<PathBuf> {
    let dir = absolute(requested)?;
    let report = resolved_key(&dir)?;
    let output = resolved_key(&plan.destination)?;
    let mut trees = vec![output];
    for root in &plan.roots {
        trees.push(source_key(root)?);
    }
    for tree in trees {
        if report.starts_with(&tree) || tree.starts_with(&report) {
            return Err(io::Error::other("report folder overlaps a copy path"));
        }
    }
    create_dirs(&dir, job)?;
    Ok(dir)
}

pub fn validate(source: &Path, destination: &Path) -> io::Result<Roots> {
    let input = source;
    let source = absolute(input).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("Invalid source '{}': {err}", input.display()),
        )
    })?;
    let source_error = |err: io::Error| {
        let message = if err.kind() == ErrorKind::NotFound {
            format!(
                "Source not found: '{}'. Choose an existing file or folder.",
                input.display()
            )
        } else {
            format!("Cannot access source '{}': {err}", input.display())
        };
        io::Error::new(err.kind(), message)
    };
    if let Some(parent) = source.parent().filter(|p| p.has_root()) {
        check_dir(parent).map_err(source_error)?;
    }
    let meta = fs::symlink_metadata(&source).map_err(source_error)?;
    if let Some(reason) = unsupported(&meta) {
        return Err(io::Error::other(format!(
            "unsupported source root: {reason}"
        )));
    }
    let destination = absolute(destination).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("Invalid destination '{}': {err}", destination.display()),
        )
    })?;
    let existing = existing_dir(&destination)?;
    if meta.is_dir() {
        let resolved_src = fs::canonicalize(&source)?;
        let resolved_dst = fs::canonicalize(existing)?.join(
            destination
                .strip_prefix(existing)
                .map_err(io::Error::other)?,
        );
        if resolved_src.starts_with(&resolved_dst)
            || resolved_dst.starts_with(&resolved_src)
            || contains_id(existing, win::id(&source)?)?
            || (destination == existing && contains_id(&source, win::id(existing)?)?)
        {
            return Err(io::Error::other(
                "source and destination directories overlap",
            ));
        }
    } else {
        let name = source
            .file_name()
            .ok_or_else(|| io::Error::other("missing source filename"))?;
        let target = destination.join(name);
        if lookup(&target)?.is_some() && win::id(&target)? == win::id(&source)? {
            return Err(io::Error::other("destination refers to the source file"));
        }
    }
    Ok(Roots {
        source,
        destination,
        directory: meta.is_dir(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_and_offline_flags_are_rejected_before_opening() {
        assert_eq!(
            unsupported_flags(FILE_ATTRIBUTE_ENCRYPTED),
            Some("encrypted")
        );
        for flag in [
            FILE_ATTRIBUTE_OFFLINE,
            FILE_ATTRIBUTE_RECALL_ON_OPEN,
            FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        ] {
            assert_eq!(
                unsupported_flags(flag),
                Some("offline or cloud placeholder")
            );
        }
    }

    #[test]
    fn check_dir_id_detects_a_replaced_directory() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("dir");
        fs::create_dir(&dir)?;
        let id = check_dir(&dir)?;
        check_dir_id(&dir, id)?;
        fs::remove_dir(&dir)?;
        fs::create_dir(&dir)?;
        assert!(check_dir_id(&dir, id).is_err());
        Ok(())
    }
}
