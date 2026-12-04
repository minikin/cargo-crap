//! A mechanical reader of a Git worktree. It runs the `git` executable found
//! on `PATH` and knows nothing about syntax or report rows.
//!
//! Every command runs in the worktree root behind `--literal-pathspecs` and
//! `core.quotePath=false`, so a path such as `src/[slug]/page.ts` names only
//! itself and comes back spelled as committed. Paths inside the worktree
//! must be UTF-8 on every platform. The root itself need not be.

use std::collections::{BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

const GIT: &str = "git";

/// A full commit hash: 40 lowercase hex digits for SHA-1, 64 for SHA-256.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CommitId(String);

impl CommitId {
    #[must_use]
    pub fn parse(hex: &str) -> Option<Self> {
        let lower_hex = hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        (matches!(hex.len(), 40 | 64) && lower_hex).then(|| Self(hex.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CommitId {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A blob written to a scratch store, named by its object id.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ObjectId(String);

impl ObjectId {
    fn as_os_str(&self) -> &OsStr {
        OsStr::new(&self.0)
    }
}

/// The merge base Git picks, how many best common ancestors exist (more
/// than one in criss-cross history) and whether the clone is shallow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeBase {
    pub commit: CommitId,
    pub count: usize,
    pub shallow: bool,
}

#[derive(Debug)]
#[non_exhaustive]
pub enum GitError {
    GitMissing,
    NotAWorktree {
        dir: PathBuf,
        stderr: String,
    },
    UnbornHead,
    OptionLikeRevision {
        rev: String,
    },
    NotACommit {
        rev: String,
    },
    /// No merge base among the fetched commits of a shallow clone: deeper
    /// history may still hold one.
    ShallowHistory {
        rev: CommitId,
        head: CommitId,
    },
    UnrelatedHistories {
        rev: CommitId,
        head: CommitId,
    },
    Failed {
        command: String,
        stderr: String,
    },
    Unexpected {
        command: String,
        output: String,
    },
    Io {
        path: PathBuf,
        source: io::Error,
    },
}

impl fmt::Display for GitError {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        match self {
            Self::GitMissing => f.write_str("git executable not found on PATH"),
            Self::NotAWorktree { dir, stderr } => {
                write!(f, "{} is not inside a Git worktree", dir.display())?;
                with_detail(f, stderr)
            },
            Self::UnbornHead => f.write_str("HEAD has no commit"),
            Self::OptionLikeRevision { rev } => write!(f, "revision {rev} must not start with -"),
            Self::NotACommit { rev } => write!(f, "{rev} is not a commit"),
            Self::ShallowHistory { rev, head } => write!(
                f,
                "no merge base of {rev} and {head} in this shallow clone: \
                 check out with fetch-depth: 0 or run git fetch --deepen=<n>"
            ),
            Self::UnrelatedHistories { rev, head } => {
                write!(f, "no merge base of {rev} and {head}: unrelated histories")
            },
            Self::Failed { command, stderr } => {
                write!(f, "{command} failed")?;
                with_detail(f, stderr)
            },
            Self::Unexpected { command, output } => {
                write!(f, "{command} printed unexpected output: {output:?}")
            },
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
        }
    }
}

fn with_detail(
    f: &mut fmt::Formatter<'_>,
    stderr: &str,
) -> fmt::Result {
    match stderr.trim() {
        "" => Ok(()),
        detail => write!(f, ": {detail}"),
    }
}

impl std::error::Error for GitError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> GitError + '_ {
    move |source| GitError::Io {
        path: path.to_path_buf(),
        source,
    }
}

struct Ran {
    command: String,
    output: Output,
}

impl Ran {
    fn code(&self) -> Option<i32> {
        self.output.status.code()
    }

    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.output.stderr).into_owned()
    }

    fn failed(self) -> GitError {
        GitError::Failed {
            stderr: self.stderr(),
            command: self.command,
        }
    }

    fn bytes(self) -> Result<Vec<u8>, GitError> {
        if self.output.status.success() {
            Ok(self.output.stdout)
        } else {
            Err(self.failed())
        }
    }

    fn stdout(self) -> Result<String, GitError> {
        let command = self.command.clone();
        String::from_utf8(self.bytes()?).map_err(|e| GitError::Unexpected {
            command,
            output: String::from_utf8_lossy(e.as_bytes()).into_owned(),
        })
    }

    fn parsed<T>(
        self,
        parse: impl FnOnce(&str) -> Result<T, String>,
    ) -> Result<T, GitError> {
        let command = self.command.clone();
        parse(&self.stdout()?).map_err(|output| GitError::Unexpected { command, output })
    }

    fn line(self) -> Result<String, GitError> {
        let text = self.stdout()?;
        Ok(text.strip_suffix('\n').unwrap_or(&text).to_owned())
    }

    fn commit(self) -> Result<CommitId, GitError> {
        let command = self.command.clone();
        let line = self.line()?;
        CommitId::parse(&line).ok_or(GitError::Unexpected {
            command,
            output: line,
        })
    }

    /// Object ids and commit ids share one form.
    fn object_id(self) -> Result<ObjectId, GitError> {
        self.commit().map(|CommitId(hex)| ObjectId(hex))
    }
}

// One function with both arms: a separate non-Unix function would be
// mutated and never compiled on the machines that run mutation tests.
#[cfg_attr(unix, expect(clippy::unnecessary_wraps, reason = "fallible off Unix"))]
fn path_from_bytes(bytes: Vec<u8>) -> Result<PathBuf, Vec<u8>> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(PathBuf::from(OsString::from_vec(bytes)))
    }
    #[cfg(not(unix))]
    {
        String::from_utf8(bytes)
            .map(PathBuf::from)
            .map_err(std::string::FromUtf8Error::into_bytes)
    }
}

fn describe(args: &[OsString]) -> String {
    let mut command = GIT.to_owned();
    for arg in args {
        command.push(' ');
        command.push_str(&arg.to_string_lossy());
    }
    command
}

/// Inherited variables that would point Git at another repository, index,
/// object or reference store, rewrite the history it reads, or turn on
/// pathspec magic. Git refuses glob and icase magic beside
/// `--literal-pathspecs`, and `check-ignore` refuses every pathspec setting.
/// `GIT_DIFF_OPTS=--unified=<n>` would override `-U0`.
const INHERITED: [&str; 16] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_REFERENCE_BACKEND",
    "GIT_SHALLOW_FILE",
    "GIT_GRAFT_FILE",
    "GIT_PREFIX",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
    "GIT_DIFF_OPTS",
];

/// Drops the inherited variables that would make `git` read another
/// repository or history than the one under its working directory, or
/// refuse or reinterpret a path it is given. Every front end that runs Git
/// on the user's worktree applies it.
pub fn scrub(command: &mut Command) -> &mut Command {
    for name in INHERITED {
        command.env_remove(name);
    }
    command
}

fn command(
    program: &str,
    dir: &Path,
) -> Command {
    let mut command = Command::new(program);
    scrub(&mut command)
        .args([
            "--literal-pathspecs",
            "-c",
            "core.quotePath=false",
            "-c",
            "core.fsmonitor=false",
        ])
        .current_dir(dir);
    command
}

fn run<I, S>(
    program: &str,
    dir: &Path,
    args: I,
) -> Result<Ran, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    spawn(command(program, dir), dir, args)
}

fn spawn<I, S>(
    mut git: Command,
    dir: &Path,
    args: I,
) -> Result<Ran, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let args: Vec<OsString> = args.into_iter().map(|a| a.as_ref().to_owned()).collect();
    let command = describe(&args);
    match git.args(&args).output() {
        Ok(output) => Ok(Ran { command, output }),
        Err(e) => Err(spawn_error(&e, dir, command)),
    }
}

fn spawn_error(
    e: &io::Error,
    dir: &Path,
    command: String,
) -> GitError {
    let missing = matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    );
    // A working directory that is missing or a file fails the spawn as if
    // the executable were.
    if missing && !dir.is_dir() {
        GitError::NotAWorktree {
            dir: dir.to_path_buf(),
            stderr: e.to_string(),
        }
    } else if e.kind() == io::ErrorKind::NotFound {
        GitError::GitMissing
    } else {
        GitError::Failed {
            command,
            stderr: e.to_string(),
        }
    }
}

/// Kills and reaps a child whose output was read only in part.
struct Reaped(Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// How many leading bytes of a side are searched for a NUL, as Git does.
const BINARY_PROBE: usize = 8000;

/// A Git file mode as the raw diff prints it, in octal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Mode(pub u32);

impl Mode {
    pub const REGULAR: Self = Self(0o100_644);
    pub const EXECUTABLE: Self = Self(0o100_755);
    pub const SYMLINK: Self = Self(0o120_000);
    pub const GITLINK: Self = Self(0o160_000);

    /// A regular file, executable or not: the only kind with text to read.
    #[must_use]
    pub fn is_regular(self) -> bool {
        self == Self::REGULAR || self == Self::EXECUTABLE
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChangeStatus {
    Added,
    Modified,
    Renamed,
    Deleted,
    TypeChanged,
}

/// One side of a change. `binary` is true when the side's first 8000 bytes
/// hold a NUL: the blob at the base for the old side, the working-tree file
/// for the new side, whatever `.gitattributes` says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Side {
    pub path: PathBuf,
    pub mode: Mode,
    pub binary: bool,
}

/// A path that differs between a base commit and the working tree.
/// `untracked` marks a new side that is not in the index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub status: ChangeStatus,
    pub old: Option<Side>,
    pub new: Option<Side>,
    pub untracked: bool,
}

impl Change {
    fn key(&self) -> &Path {
        let side = self.new.as_ref().or(self.old.as_ref());
        side.map_or(Path::new(""), |s| s.path.as_path())
    }
}

/// A zero-context hunk. A head count of 0 is a deletion point after head
/// line `head_start`, and 0 there is the point before line 1. A base count
/// of 0 removes no base line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Hunk {
    pub base_start: u32,
    pub base_count: u32,
    pub head_start: u32,
    pub head_count: u32,
}

#[derive(Debug, PartialEq, Eq)]
struct RawRecord {
    status: u8,
    old_mode: Mode,
    new_mode: Mode,
    paths: Vec<String>,
}

fn parse_mode(octal: &str) -> Option<Mode> {
    let digits = octal.len() == 6 && octal.bytes().all(|b| matches!(b, b'0'..=b'7'));
    digits
        .then(|| u32::from_str_radix(octal, 8).ok())
        .flatten()
        .map(Mode)
}

fn parse_raw(raw: &str) -> Result<Vec<RawRecord>, String> {
    let mut fields = raw.split('\0');
    let mut records = Vec::new();
    while let Some(header) = fields.next() {
        if header.is_empty() {
            continue;
        }
        let record = parse_raw_header(header).ok_or_else(|| header.to_owned())?;
        let wanted = if matches!(record.status, b'R' | b'C') {
            2
        } else {
            1
        };
        let paths: Vec<String> = fields.by_ref().take(wanted).map(str::to_owned).collect();
        if paths.len() != wanted || paths.iter().any(String::is_empty) {
            return Err(header.to_owned());
        }
        records.push(RawRecord { paths, ..record });
    }
    Ok(records)
}

/// `:<old mode> <new mode> <old id> <new id> <status>[score]`.
fn parse_raw_header(header: &str) -> Option<RawRecord> {
    let mut words = header.strip_prefix(':')?.split(' ');
    let old_mode = parse_mode(words.next()?)?;
    let new_mode = parse_mode(words.next()?)?;
    let status = words.nth(2)?.bytes().next()?;
    Some(RawRecord {
        status,
        old_mode,
        new_mode,
        paths: Vec::new(),
    })
}

fn has_nul(bytes: &[u8]) -> bool {
    bytes.iter().take(BINARY_PROBE).any(|&b| b == 0)
}

fn parse_count(digits: &[u8]) -> Option<u32> {
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(digits).ok()?.parse().ok()
}

/// `<start>[,<count>]`, with an omitted count read as 1.
fn parse_range(range: &[u8]) -> Option<(u32, u32)> {
    match range.iter().position(|&b| b == b',') {
        Some(comma) => Some((
            parse_count(&range[..comma])?,
            parse_count(&range[comma + 1..])?,
        )),
        None => Some((parse_count(range)?, 1)),
    }
}

/// `@@ -<base range> +<head range> @@[ <heading>]`.
fn parse_hunk_header(line: &[u8]) -> Option<Hunk> {
    let rest = line.strip_prefix(b"@@ -")?;
    let space = rest.iter().position(|&b| b == b' ')?;
    let (base_start, base_count) = parse_range(&rest[..space])?;
    let rest = rest[space..].strip_prefix(b" +")?;
    let space = rest.iter().position(|&b| b == b' ')?;
    let (head_start, head_count) = parse_range(&rest[..space])?;
    let after = rest[space..].strip_prefix(b" @@")?;
    (after.is_empty() || after.starts_with(b" ")).then_some(Hunk {
        base_start,
        base_count,
        head_start,
        head_count,
    })
}

/// Every hunk header of a `-U0` patch. Content lines start with `+`, `-`
/// or a space, so a line that starts with `@@ ` is always a header.
fn parse_hunks(patch: &[u8]) -> Result<Vec<Hunk>, String> {
    patch
        .split(|&b| b == b'\n')
        .filter(|line| line.starts_with(b"@@ "))
        .map(|line| {
            parse_hunk_header(line).ok_or_else(|| String::from_utf8_lossy(line).into_owned())
        })
        .collect()
}

fn parse_unmerged(listing: &str) -> Result<Vec<PathBuf>, String> {
    let mut paths = BTreeSet::new();
    for entry in listing.split('\0').filter(|e| !e.is_empty()) {
        let (_, path) = entry.split_once('\t').ok_or_else(|| entry.to_owned())?;
        paths.insert(PathBuf::from(path));
    }
    Ok(paths.into_iter().collect())
}

/// One hunk of a `-U0` patch with the head lines it adds, each ending in
/// its line feed unless Git marked it as the last line without one.
#[derive(Debug, PartialEq, Eq)]
struct Edit<'a> {
    hunk: Hunk,
    added: Vec<&'a [u8]>,
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn lines_of(text: &[u8]) -> std::slice::SplitInclusive<'_, u8, impl FnMut(&u8) -> bool> {
    text.split_inclusive(|&b| b == b'\n')
}

/// The hunks of a `-U0 --text` patch of one file pair. Hunk bodies are read
/// by their counts: an added line `++ x` prints as `+++ x`, which a prefix
/// test would take for a file header.
fn parse_patch(patch: &[u8]) -> Result<Vec<Edit<'_>>, String> {
    let mut edits = Vec::new();
    let mut files = 0;
    let mut lines = lines_of(patch).peekable();
    while let Some(line) = lines.next() {
        if line.starts_with(b"diff --git ") {
            files += 1;
            if files > 1 {
                return Err(lossy(line));
            }
        }
        if !line.starts_with(b"@@ ") {
            continue;
        }
        let header = line.strip_suffix(b"\n").unwrap_or(line);
        let hunk = parse_hunk_header(header).ok_or_else(|| lossy(header))?;
        let (mut removing, mut adding) = (hunk.base_count, hunk.head_count);
        let mut added = Vec::new();
        while removing > 0 || adding > 0 {
            let line = lines.next().ok_or_else(|| lossy(header))?;
            let unterminated = lines.next_if(|next| next.starts_with(b"\\")).is_some();
            match line.split_first() {
                Some((b'-', _)) if removing > 0 => removing -= 1,
                Some((b'+', text)) if adding > 0 => {
                    adding -= 1;
                    added.push(if unterminated {
                        text.strip_suffix(b"\n").unwrap_or(text)
                    } else {
                        text
                    });
                },
                _ => return Err(lossy(line)),
            }
        }
        edits.push(Edit { hunk, added });
    }
    Ok(edits)
}

/// `edits` applied to `base`: the head side of the patch. `None` when a
/// hunk starts before the previous one ends or runs past the end of `base`.
fn rebuild(
    base: &[u8],
    edits: &[Edit<'_>],
) -> Option<Vec<u8>> {
    let lines: Vec<&[u8]> = lines_of(base).collect();
    let mut head = Vec::with_capacity(base.len());
    let mut next = 0;
    for Edit { hunk, added } in edits {
        let kept = first_line(hunk.base_start, hunk.base_count).checked_sub(1)? as usize;
        let end = kept + hunk.base_count as usize;
        lines.get(kept..end)?;
        head.extend(lines.get(next..kept)?.concat());
        head.extend(added.concat());
        next = end;
    }
    head.extend(lines[next..].concat());
    Some(head)
}

/// A line's text and whether a line feed ends it, with the CR before that
/// line feed dropped, as `--ignore-cr-at-eol` compares lines.
fn line_body(line: &[u8]) -> (&[u8], bool) {
    match line.strip_suffix(b"\n") {
        Some(body) => (body.strip_suffix(b"\r").unwrap_or(body), true),
        None => (line, false),
    }
}

fn same_lines(
    a: &[u8],
    b: &[u8],
) -> bool {
    lines_of(a).map(line_body).eq(lines_of(b).map(line_body))
}

/// Where a line of the converted head lands among the raw head lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Landing {
    Lines {
        first: u32,
        last: u32,
    },
    /// No raw line: the position after raw line `n`, 0 before line 1.
    After(u32),
}

impl Landing {
    fn line(at: u32) -> Self {
        Self::Lines {
            first: at,
            last: at,
        }
    }

    /// The raw line a deletion point after this landing follows.
    fn after(self) -> u32 {
        match self {
            Self::Lines { last, .. } => last,
            Self::After(line) => line,
        }
    }
}

/// The first line a range covers. A range with count 0 sits after `start`,
/// so the line it would begin is the next one.
fn first_line(
    start: u32,
    count: u32,
) -> u32 {
    if count == 0 { start + 1 } else { start }
}

/// The last line a range covers, or for count 0 the line it sits after.
fn last_line(
    start: u32,
    count: u32,
) -> u32 {
    first_line(start, count) + count - 1
}

/// Whether converted `line` lies inside alignment hunk `a`.
fn spans(
    a: &Hunk,
    line: u32,
) -> bool {
    let first = first_line(a.head_start, a.head_count);
    first <= line && line - first < a.head_count
}

/// The hunks of the raw head (base side) against the converted head (head
/// side), walked once for converted lines that never decrease, as Git
/// prints the hunks of one file.
struct Alignment<'a> {
    rest: &'a [Hunk],
    raw_end: u32,
    converted_end: u32,
}

impl<'a> Alignment<'a> {
    fn new(hunks: &'a [Hunk]) -> Self {
        Self {
            rest: hunks,
            raw_end: 0,
            converted_end: 0,
        }
    }

    /// Passes the alignment hunks that end before converted `line`.
    fn seek(
        &mut self,
        line: u32,
    ) -> Option<&'a Hunk> {
        while let Some((a, rest)) = self.rest.split_first()
            && last_line(a.head_start, a.head_count) < line
        {
            self.raw_end = last_line(a.base_start, a.base_count);
            self.converted_end = last_line(a.head_start, a.head_count);
            self.rest = rest;
        }
        self.rest.first()
    }

    fn land(
        &mut self,
        line: u32,
    ) -> Landing {
        match self.seek(line) {
            Some(a) if spans(a, line) => {
                let raw = first_line(a.base_start, a.base_count);
                if a.base_count == a.head_count {
                    Landing::line(raw + line - first_line(a.head_start, a.head_count))
                } else if a.base_count == 0 {
                    Landing::After(a.base_start)
                } else {
                    Landing::Lines {
                        first: raw,
                        last: raw + a.base_count - 1,
                    }
                }
            },
            _ => Landing::line(self.raw_end + line - self.converted_end),
        }
    }

    /// The raw head range of a hunk over converted lines: from the first to
    /// the last raw line its lines land on, or a deletion point when none
    /// does.
    fn land_added(
        &mut self,
        start: u32,
        count: u32,
    ) -> (u32, u32) {
        let point = self.land(start).after();
        let mut span = None;
        for line in start..start + count {
            if let Landing::Lines { first, last } = self.land(line) {
                span = Some(span.map_or((first, last), |(first, _)| (first, last)));
            }
        }
        span.map_or((point, 0), |(first, last)| (first, last + 1 - first))
    }

    /// A deletion point after converted line `k`. When `k` and `k + 1` share
    /// one unequal alignment hunk, the deletion fell inside the raw lines
    /// that hunk rewrote, so they count as changed.
    fn land_deletion(
        &mut self,
        k: u32,
    ) -> (u32, u32) {
        let point = self.land(k).after();
        match self.rest.first() {
            Some(a) if a.base_count != a.head_count && spans(a, k) && spans(a, k + 1) => {
                (a.base_start, a.base_count)
            },
            _ => (point, 0),
        }
    }
}

/// Renumbers the head side of `hunks`, taken over the converted head, onto
/// the raw head through `alignment`. Base numbers stay as they are.
fn remap(
    hunks: Vec<Hunk>,
    alignment: &[Hunk],
) -> Vec<Hunk> {
    let mut alignment = Alignment::new(alignment);
    hunks
        .into_iter()
        .map(|hunk| {
            let (head_start, head_count) = if hunk.head_count == 0 {
                alignment.land_deletion(hunk.head_start)
            } else {
                alignment.land_added(hunk.head_start, hunk.head_count)
            };
            Hunk {
                head_start,
                head_count,
                ..hunk
            }
        })
        .collect()
}

/// A temporary object directory that borrows the repository's objects as
/// an alternate, so hashing the working tree writes nothing into the
/// user's object store. Removed on drop.
#[derive(Debug)]
struct Scratch {
    dir: PathBuf,
    alternates: OsString,
}

impl Scratch {
    fn new(objects: &Path) -> io::Result<Self> {
        Self::in_dir(&temp_root(), &NEXT_TEMP, objects)
    }

    fn in_dir(
        parent: &Path,
        next: &AtomicU64,
        objects: &Path,
    ) -> io::Result<Self> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(false);
        // Loose objects of private source in a shared temp directory.
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        for _ in 0..TEMP_ATTEMPTS {
            let dir = parent.join(scratch_name(next.fetch_add(1, Ordering::Relaxed)));
            match builder.create(&dir) {
                Ok(()) => {
                    return Ok(Self {
                        dir,
                        alternates: quoted_alternate(objects),
                    });
                },
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {},
                Err(e) => return Err(e),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    fn command(
        &self,
        program: &str,
        root: &Path,
    ) -> Command {
        let mut git = command(program, root);
        git.env("GIT_OBJECT_DIRECTORY", &self.dir)
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &self.alternates);
        git
    }
}

impl Drop for Scratch {
    // Git writes loose objects read-only. On Windows the standard library's
    // `remove_dir_all` removes read-only files too: the reconciled hunk
    // tests check on every platform that no store is left behind.
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// The temporary directory made absolute: Git runs from the worktree root,
/// so a relative `TMPDIR` would name another directory there.
fn temp_root() -> PathBuf {
    let dir = std::env::temp_dir();
    // Only an empty path has no absolute form, and it stays as it was.
    std::path::absolute(&dir).unwrap_or(dir)
}

fn scratch_name(n: u64) -> String {
    format!("cargo-crap-git-{}-{n}.objects", std::process::id())
}

/// Git splits `GIT_ALTERNATE_OBJECT_DIRECTORIES` on the platform's path
/// separator unless an entry is a C-style quoted string, so the one entry
/// is always quoted.
fn quoted_alternate(objects: &Path) -> OsString {
    let mut quoted = vec![b'"'];
    for &byte in objects.as_os_str().as_encoded_bytes() {
        if matches!(byte, b'"' | b'\\') {
            quoted.push(b'\\');
        }
        quoted.push(byte);
    }
    quoted.push(b'"');
    // The object directory came from Git's output through `path_from_bytes`,
    // and escaping inserts ASCII only, so the bytes still form a path.
    path_from_bytes(quoted)
        .expect("an escaped object directory is a path")
        .into_os_string()
}

/// Git records a regular file as executable by its owner execute bit.
fn is_executable(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o100 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

fn mode_of(meta: &fs::Metadata) -> Mode {
    if meta.file_type().is_symlink() {
        Mode::SYMLINK
    } else if meta.is_dir() {
        Mode::GITLINK
    } else if is_executable(meta) {
        Mode::EXECUTABLE
    } else {
        Mode::REGULAR
    }
}

fn file_prefix(path: &Path) -> io::Result<Vec<u8>> {
    let mut prefix = Vec::new();
    fs::File::open(path)?
        .take(BINARY_PROBE as u64)
        .read_to_end(&mut prefix)?;
    Ok(prefix)
}

/// The empty side an untracked file with no base is compared with, which
/// only `git diff --no-index` can do. Removed on drop.
#[derive(Debug)]
struct TempFile(PathBuf);

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Names taken before giving up: another process holding this many names
/// with our process id is a stale leftover, not a race.
const TEMP_ATTEMPTS: usize = 100;

impl TempFile {
    fn with(bytes: &[u8]) -> io::Result<Self> {
        Self::in_dir(&temp_root(), &NEXT_TEMP, bytes)
    }

    fn in_dir(
        dir: &Path,
        next: &AtomicU64,
        bytes: &[u8],
    ) -> io::Result<Self> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        // The base blob may be private source in a shared temp directory.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        for _ in 0..TEMP_ATTEMPTS {
            let path = dir.join(temp_name(next.fetch_add(1, Ordering::Relaxed)));
            match options.open(&path) {
                Ok(mut file) => {
                    let temp = Self(path);
                    let wrote = file.write_all(bytes);
                    // Closed before a failed write drops `temp`: Windows
                    // cannot remove a file that is still open.
                    drop(file);
                    wrote?;
                    return Ok(temp);
                },
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {},
                Err(e) => return Err(e),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }
}

/// `git merge-base --all` lists at least the base `git merge-base` found.
fn best_ancestors(
    command: String,
    all: String,
) -> Result<usize, GitError> {
    match all.lines().count() {
        0 => Err(GitError::Unexpected {
            command,
            output: all,
        }),
        count => Ok(count),
    }
}

/// At most [`BINARY_PROBE`] bytes of a child's stdout. A short read is
/// trusted only when the child then exits successfully.
fn read_prefix(
    child: Child,
    command: String,
) -> Result<Vec<u8>, GitError> {
    let mut child = Reaped(child);
    let stdout = child.0.stdout.take();
    let stderr = child.0.stderr.take();
    let mut prefix = Vec::new();
    let (read, diagnostic) = std::thread::scope(|scope| {
        // Drained beside stdout: a child that fills the stderr pipe first
        // would otherwise block before writing the blob.
        let drain = scope.spawn(move || {
            let mut text = Vec::new();
            if let Some(mut pipe) = stderr {
                let _ = pipe.read_to_end(&mut text);
            }
            text
        });
        let read = stdout.map_or(Ok(0), |out| {
            out.take(BINARY_PROBE as u64).read_to_end(&mut prefix)
        });
        // A child still running after the cap keeps stderr open.
        if !matches!(read, Ok(n) if n < BINARY_PROBE) {
            let _ = child.0.kill();
        }
        (read, drain.join().unwrap_or_default())
    });
    let failed = |stderr: String| GitError::Failed { command, stderr };
    match read {
        Err(e) => Err(failed(e.to_string())),
        Ok(BINARY_PROBE) => Ok(prefix),
        Ok(_) => match child.0.wait() {
            Ok(status) if status.success() => Ok(prefix),
            Ok(_) => Err(failed(String::from_utf8_lossy(&diagnostic).into_owned())),
            Err(e) => Err(failed(e.to_string())),
        },
    }
}

fn blob_args(
    commit: &CommitId,
    path: &Path,
) -> [OsString; 3] {
    let mut object = OsString::from(format!("{commit}:"));
    object.push(path);
    [OsString::from("cat-file"), OsString::from("blob"), object]
}

fn temp_name(n: u64) -> String {
    format!("cargo-crap-git-{}-{n}.base", std::process::id())
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Keep diff output independent of user configuration.
const OUTPUT_FLAGS: [&str; 4] = [
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--no-relative",
];

/// `--text` keeps a `binary` or `-diff` attribute from hiding the hunks of
/// a pair whose two sides are text.
const PATCH_FLAGS: [&str; 5] = [
    "--diff-algorithm=myers",
    "--no-indent-heuristic",
    "--text",
    "-U0",
    "--inter-hunk-context=0",
];

/// `-l0` overrides `diff.renameLimit` so Git's pairwise rename check stays on
/// regardless of repository size or user configuration.
const RENAME_FLAGS: [&str; 2] = ["--find-renames=50%", "-l0"];

/// How `Repo::hunks` reads a change.
enum Reading<'a> {
    /// Out of the index, with a regular old side at the same path.
    Reconciled(&'a Side, &'a Side),
    /// Out of the index with no old side.
    Untracked,
    /// In the index, with a regular new side and no old side or a regular one.
    Aligned(&'a Side),
    /// Any other change, whose hunks Git prints with nothing to renumber.
    AsPrinted,
}

impl<'a> Reading<'a> {
    fn of(change: &'a Change) -> Self {
        let regular = |side: &Side| side.mode.is_regular();
        match (change.untracked, &change.old, &change.new) {
            (true, Some(old), Some(new)) => Self::Reconciled(old, new),
            (true, ..) => Self::Untracked,
            (false, old, Some(new)) if regular(new) && old.as_ref().is_none_or(regular) => {
                Self::Aligned(new)
            },
            _ => Self::AsPrinted,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Repo {
    root: PathBuf,
    program: &'static str,
    objects: OnceLock<PathBuf>,
}

impl Repo {
    pub fn open(cwd: &Path) -> Result<Self, GitError> {
        Self::open_with(GIT, cwd)
    }

    fn open_with(
        program: &'static str,
        cwd: &Path,
    ) -> Result<Self, GitError> {
        // Git exits 128 both outside a repository and on a broken one, so
        // only its message tells them apart: read it untranslated.
        let mut discover = command(program, cwd);
        discover.env("LC_ALL", "C").env_remove("LANGUAGE");
        let ran = spawn(discover, cwd, ["rev-parse", "--show-toplevel"])?;
        if ran.output.status.success() {
            let command = ran.command.clone();
            let mut root = ran.bytes()?;
            if root.last() == Some(&b'\n') {
                root.pop();
            }
            return match path_from_bytes(root) {
                Ok(root) => Ok(Self {
                    root,
                    program,
                    objects: OnceLock::new(),
                }),
                Err(bytes) => Err(GitError::Unexpected {
                    command,
                    output: String::from_utf8_lossy(&bytes).into_owned(),
                }),
            };
        }
        let stderr = ran.stderr();
        // Older Git reports a broken `.git` pointer as "fatal: not a git
        // repository: <path>", which is a failure, not an outside directory.
        let outside = stderr
            .lines()
            .any(|line| line.starts_with("fatal: not a git repository (or any"));
        // A bare repository, or a directory inside `.git`, has a Git
        // directory but no worktree.
        if outside
            || run(program, cwd, ["rev-parse", "--git-dir"])?
                .output
                .status
                .success()
        {
            return Err(GitError::NotAWorktree {
                dir: cwd.to_path_buf(),
                stderr,
            });
        }
        Err(ran.failed())
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn run<I, S>(
        &self,
        args: I,
    ) -> Result<Ran, GitError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        run(self.program, &self.root, args)
    }

    /// `None` when `spec` names no commit, which `rev-parse --verify -q`
    /// reports with exit status 1.
    fn verify(
        &self,
        spec: &str,
    ) -> Result<Option<CommitId>, GitError> {
        let ran = self.run(["rev-parse", "--verify", "-q", "--end-of-options", spec])?;
        match ran.code() {
            Some(0) => ran.commit().map(Some),
            Some(1) => Ok(None),
            _ => Err(ran.failed()),
        }
    }

    /// Refuses a revision that starts with `-` before running Git, so it can
    /// never be read as an option.
    pub fn resolve_commit(
        &self,
        rev: &str,
    ) -> Result<CommitId, GitError> {
        if rev.starts_with('-') {
            return Err(GitError::OptionLikeRevision {
                rev: rev.to_owned(),
            });
        }
        self.verify(&format!("{rev}^{{commit}}"))?
            .ok_or_else(|| GitError::NotACommit {
                rev: rev.to_owned(),
            })
    }

    pub fn head(&self) -> Result<CommitId, GitError> {
        self.verify("HEAD^{commit}")?.ok_or(GitError::UnbornHead)
    }

    /// True when the index or the working tree differs from HEAD, or an
    /// untracked file that no ignore rule covers exists.
    pub fn is_dirty(&self) -> Result<bool, GitError> {
        let status = self
            .run(["status", "--porcelain=v1", "-z", "--untracked-files=normal"])?
            .bytes()?;
        Ok(!status.is_empty())
    }

    fn is_shallow(&self) -> Result<bool, GitError> {
        let ran = self.run(["rev-parse", "--is-shallow-repository"])?;
        let command = ran.command.clone();
        match ran.line()?.as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            other => Err(GitError::Unexpected {
                command,
                output: other.to_owned(),
            }),
        }
    }

    pub fn merge_base(
        &self,
        rev: &CommitId,
        head: &CommitId,
    ) -> Result<MergeBase, GitError> {
        let shallow = self.is_shallow()?;
        let ran = self.run(["merge-base", rev.as_str(), head.as_str()])?;
        match ran.code() {
            Some(0) => {},
            Some(1) if shallow => {
                return Err(GitError::ShallowHistory {
                    rev: rev.clone(),
                    head: head.clone(),
                });
            },
            Some(1) => {
                return Err(GitError::UnrelatedHistories {
                    rev: rev.clone(),
                    head: head.clone(),
                });
            },
            _ => return Err(ran.failed()),
        }
        let commit = ran.commit()?;
        let ran = self.run(["merge-base", "--all", rev.as_str(), head.as_str()])?;
        let command = ran.command.clone();
        Ok(MergeBase {
            commit,
            count: best_ancestors(command, ran.stdout()?)?,
            shallow,
        })
    }

    /// Paths with an index stage above 0. The index is read rather than the
    /// working tree, so a resolution that is written but not staged is still
    /// reported, which a tree-to-working-tree diff cannot detect.
    pub fn unmerged(&self) -> Result<Vec<PathBuf>, GitError> {
        self.run(["ls-files", "--unmerged", "-z"])?
            .parsed(parse_unmerged)
    }

    /// Changes between `base` and the working tree, index edits and
    /// untracked files included, sorted by path. Rename detection is on and
    /// copy detection off.
    pub fn changes(
        &self,
        base: &CommitId,
    ) -> Result<Vec<Change>, GitError> {
        let mut args = vec!["diff"];
        args.extend(OUTPUT_FLAGS);
        args.extend(RENAME_FLAGS);
        args.extend(["--raw", "-z", base.as_str(), "--"]);
        let ran = self.run(args)?;
        let command = ran.command.clone();
        let mut changes = Vec::new();
        for record in ran.parsed(parse_raw)? {
            changes.push(self.change(base, &record, &command)?);
        }
        let mut deleted: HashMap<PathBuf, usize> = changes
            .iter()
            .enumerate()
            .filter(|(_, c)| c.status == ChangeStatus::Deleted)
            .filter_map(|(i, c)| c.old.as_ref().map(|old| (old, i)))
            .filter(|(old, _)| old.mode.is_regular())
            .map(|(old, i)| (old.path.clone(), i))
            .collect();
        let untracked = self
            .run(["ls-files", "--others", "--exclude-standard", "-z"])?
            .stdout()?;
        // An untracked nested repository is listed as `dir/`, and the diff
        // names a tracked one without the slash.
        for path in untracked.split('\0').filter(|p| !p.is_empty()) {
            let path = PathBuf::from(path.trim_end_matches('/'));
            self.add_untracked(&mut changes, &mut deleted, path)?;
        }
        changes.sort_by(|a, b| a.key().cmp(b.key()));
        Ok(changes)
    }

    fn change(
        &self,
        base: &CommitId,
        record: &RawRecord,
        command: &str,
    ) -> Result<Change, GitError> {
        let status = match record.status {
            b'A' => ChangeStatus::Added,
            b'M' => ChangeStatus::Modified,
            b'R' => ChangeStatus::Renamed,
            b'D' => ChangeStatus::Deleted,
            b'T' => ChangeStatus::TypeChanged,
            other => {
                return Err(GitError::Unexpected {
                    command: command.to_owned(),
                    output: format!("{} {}", char::from(other), record.paths.join(" ")),
                });
            },
        };
        let old_path = PathBuf::from(&record.paths[0]);
        let new_path = PathBuf::from(&record.paths[record.paths.len() - 1]);
        let old = match status {
            ChangeStatus::Added => None,
            _ => Some(self.old_side(base, old_path, record.old_mode)?),
        };
        let new = match status {
            ChangeStatus::Deleted => None,
            _ => Some(self.new_side(new_path, record.new_mode)?),
        };
        Ok(Change {
            status,
            old,
            new,
            untracked: false,
        })
    }

    fn old_side(
        &self,
        base: &CommitId,
        path: PathBuf,
        mode: Mode,
    ) -> Result<Side, GitError> {
        let binary = mode.is_regular() && has_nul(&self.blob_prefix(base, &path)?);
        Ok(Side { path, mode, binary })
    }

    fn new_side(
        &self,
        path: PathBuf,
        mode: Mode,
    ) -> Result<Side, GitError> {
        let file = self.root.join(&path);
        let binary = mode.is_regular() && has_nul(&file_prefix(&file).map_err(io_error(&file))?);
        Ok(Side { path, mode, binary })
    }

    /// An untracked regular file where the diff records a regular file as
    /// deleted is that file taken out of the index: one modification.
    fn add_untracked(
        &self,
        changes: &mut Vec<Change>,
        deleted: &mut HashMap<PathBuf, usize>,
        path: PathBuf,
    ) -> Result<(), GitError> {
        let file = self.root.join(&path);
        let meta = fs::symlink_metadata(&file).map_err(io_error(&file))?;
        let new = self.new_side(path, mode_of(&meta))?;
        let reconciled = if new.mode.is_regular() {
            deleted.remove(&new.path)
        } else {
            None
        };
        match reconciled {
            Some(i) => {
                let change = &mut changes[i];
                change.status = ChangeStatus::Modified;
                change.new = Some(new);
                change.untracked = true;
            },
            None => changes.push(Change {
                status: ChangeStatus::Added,
                old: None,
                new: Some(new),
                untracked: true,
            }),
        }
        Ok(())
    }

    /// The zero-context hunks of one change, with the head side numbered on
    /// the lines on disk. A change in the index with a regular new side and
    /// no old side or a regular one takes Git's own diff of the base with
    /// the working tree, renumbered through the head Git compared. A
    /// reconciled change has no index-aware diff, so its base blob is
    /// compared with its working-tree bytes converted at the new path. A new
    /// side outside the index with no old side is compared with nothing
    /// through `git diff --no-index`. Any other change takes Git's hunks as
    /// they are.
    pub fn hunks(
        &self,
        base: &CommitId,
        change: &Change,
    ) -> Result<Vec<Hunk>, GitError> {
        match Reading::of(change) {
            Reading::Reconciled(old, new) => self.reconciled_hunks(base, old, new),
            Reading::Untracked => self.untracked_hunks(change),
            Reading::Aligned(new) => self.aligned_hunks(base, change, new),
            Reading::AsPrinted => self.tracked_hunks(base, change),
        }
    }

    fn tracked_hunks(
        &self,
        base: &CommitId,
        change: &Change,
    ) -> Result<Vec<Hunk>, GitError> {
        let (patch, command) = self.tracked_patch(base, change)?;
        parse_hunks(&patch).map_err(|output| GitError::Unexpected { command, output })
    }

    /// The patch of `git diff <base>` over the change's paths, and the
    /// command that printed it. Both paths go in the pathspec, since with
    /// the new path alone Git reports a renamed file as added.
    fn tracked_patch(
        &self,
        base: &CommitId,
        change: &Change,
    ) -> Result<(Vec<u8>, String), GitError> {
        let mut paths: Vec<&OsStr> = [&change.old, &change.new]
            .into_iter()
            .flatten()
            .map(|side| side.path.as_os_str())
            .collect();
        // With no pathspec the diff would cover the whole repository.
        if paths.is_empty() {
            return Ok((Vec::new(), String::new()));
        }
        paths.dedup();
        let mut args: Vec<&OsStr> = vec![OsStr::new("diff")];
        args.extend(OUTPUT_FLAGS.iter().chain(&PATCH_FLAGS).map(OsStr::new));
        args.extend(RENAME_FLAGS.map(OsStr::new));
        args.extend([base.as_str(), "--"].map(OsStr::new));
        args.extend(paths);
        let ran = self.run(args)?;
        let command = ran.command.clone();
        Ok((ran.bytes()?, command))
    }

    /// Git's own diff of the base with the working tree, renumbered onto the
    /// lines on disk. The stored base and the patch rebuild the exact head
    /// Git compared: the index blob of a stat-clean entry, or the working
    /// tree as Git converted it with the index at hand. Converting the file
    /// again would miss an entry staged under another clean filter and
    /// attributes Git read from the index.
    fn aligned_hunks(
        &self,
        base: &CommitId,
        change: &Change,
        new: &Side,
    ) -> Result<Vec<Hunk>, GitError> {
        let (patch, command) = self.tracked_patch(base, change)?;
        let unexpected = |output| GitError::Unexpected {
            command: command.clone(),
            output,
        };
        let edits = parse_patch(&patch).map_err(unexpected)?;
        if edits.is_empty() {
            return Ok(Vec::new());
        }
        let stored = self.stored(base, change.old.as_ref())?;
        let compared = rebuild(&stored, &edits).ok_or_else(|| unexpected(lossy(&patch)))?;
        let hunks = edits.iter().map(|edit| edit.hunk).collect();
        self.onto_disk(hunks, &self.working_bytes(new)?, &compared)
    }

    /// The base bytes of a side, or none without one.
    fn stored(
        &self,
        base: &CommitId,
        old: Option<&Side>,
    ) -> Result<Vec<u8>, GitError> {
        old.map_or_else(|| Ok(Vec::new()), |old| self.blob(base, &old.path))
    }

    /// Renumbers `hunks`, taken over `head`, onto the lines of `disk`.
    fn onto_disk(
        &self,
        hunks: Vec<Hunk>,
        disk: &[u8],
        head: &[u8],
    ) -> Result<Vec<Hunk>, GitError> {
        if same_lines(disk, head) {
            return Ok(hunks);
        }
        let scratch = self.scratch()?;
        let raw = self.hash(&scratch, disk, None)?;
        let head = self.hash(&scratch, head, None)?;
        Ok(remap(hunks, &self.alignment(&scratch, &raw, &head)?))
    }

    /// The stored base gets no conversion: a clean filter that is not
    /// idempotent would otherwise touch every line.
    fn reconciled_hunks(
        &self,
        base: &CommitId,
        old: &Side,
        new: &Side,
    ) -> Result<Vec<Hunk>, GitError> {
        let disk = self.working_bytes(new)?;
        let scratch = self.scratch()?;
        let converted = self.hash(&scratch, &disk, Some(&new.path))?;
        let mut stored = OsString::from(format!("{base}:"));
        stored.push(&old.path);
        let hunks = self.blob_hunks(&scratch, &[], &stored, converted.as_os_str())?;
        if hunks.is_empty() {
            return Ok(hunks);
        }
        let raw = self.hash(&scratch, &disk, None)?;
        if raw == converted {
            return Ok(hunks);
        }
        Ok(remap(hunks, &self.alignment(&scratch, &raw, &converted)?))
    }

    fn working_bytes(
        &self,
        side: &Side,
    ) -> Result<Vec<u8>, GitError> {
        let file = self.root.join(&side.path);
        fs::read(&file).map_err(io_error(&file))
    }

    fn scratch(&self) -> Result<Scratch, GitError> {
        Scratch::new(self.objects()?).map_err(io_error(&std::env::temp_dir()))
    }

    /// The repository's object directory, absolute, which a linked worktree
    /// shares with its main one.
    fn objects(&self) -> Result<&Path, GitError> {
        if let Some(objects) = self.objects.get() {
            return Ok(objects);
        }
        let ran = self.run(["rev-parse", "--git-path", "objects"])?;
        let command = ran.command.clone();
        let mut path = ran.bytes()?;
        if path.last() == Some(&b'\n') {
            path.pop();
        }
        let objects = path_from_bytes(path).map_err(|bytes| GitError::Unexpected {
            command,
            output: String::from_utf8_lossy(&bytes).into_owned(),
        })?;
        Ok(self.objects.get_or_init(|| self.root.join(objects)))
    }

    /// Writes `bytes` into the scratch store and returns the object id:
    /// converted as Git would store them at `path`, or unconverted.
    /// `core.safecrlf` would refuse mixed line endings that `git diff`
    /// only warns about.
    fn hash(
        &self,
        scratch: &Scratch,
        bytes: &[u8],
        path: Option<&Path>,
    ) -> Result<ObjectId, GitError> {
        let mut args: Vec<OsString> = ["-c", "core.safecrlf=false", "hash-object", "-w", "--stdin"]
            .map(OsString::from)
            .into();
        args.push(match path {
            Some(path) => {
                let mut at = OsString::from("--path=");
                at.push(path);
                at
            },
            None => OsString::from("--no-filters"),
        });
        let command = describe(&args);
        let mut git = scratch.command(self.program, &self.root);
        git.args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = git
            .spawn()
            .map_err(|e| spawn_error(&e, &self.root, command.clone()))?;
        let stdin = child.stdin.take();
        let output = std::thread::scope(|scope| {
            // A child that stops reading early reports why through its exit
            // status and stderr, so a broken pipe here says nothing more.
            scope.spawn(move || stdin.map(|mut pipe| pipe.write_all(bytes)));
            child.wait_with_output()
        })
        .map_err(|e| GitError::Failed {
            command: command.clone(),
            stderr: e.to_string(),
        })?;
        Ran { command, output }.object_id()
    }

    /// The hunks of the raw head against the head the hunks number. Line
    /// endings move no line, so a CR before a line feed is ignored.
    fn alignment(
        &self,
        scratch: &Scratch,
        raw: &ObjectId,
        head: &ObjectId,
    ) -> Result<Vec<Hunk>, GitError> {
        self.blob_hunks(
            scratch,
            &["--ignore-cr-at-eol"],
            raw.as_os_str(),
            head.as_os_str(),
        )
    }

    /// `--` keeps a file in the worktree root named like an object id from
    /// being read as a path.
    fn blob_hunks(
        &self,
        scratch: &Scratch,
        options: &[&str],
        before: &OsStr,
        after: &OsStr,
    ) -> Result<Vec<Hunk>, GitError> {
        let mut args: Vec<&OsStr> = vec![OsStr::new("diff")];
        args.extend(
            OUTPUT_FLAGS
                .iter()
                .chain(&PATCH_FLAGS)
                .chain(options)
                .map(OsStr::new),
        );
        args.extend([before, after, OsStr::new("--")]);
        let ran = spawn(scratch.command(self.program, &self.root), &self.root, args)?;
        let command = ran.command.clone();
        parse_hunks(&ran.bytes()?).map_err(|output| GitError::Unexpected { command, output })
    }

    fn untracked_hunks(
        &self,
        change: &Change,
    ) -> Result<Vec<Hunk>, GitError> {
        let Some(new) = &change.new else {
            return Ok(Vec::new());
        };
        let temp = TempFile::with(&[]).map_err(io_error(&std::env::temp_dir()))?;
        // Absolute, so a file named `-` is never read as standard input.
        let after = self.root.join(&new.path);
        let mut args: Vec<&OsStr> = vec![OsStr::new("diff"), OsStr::new("--no-index")];
        args.extend(OUTPUT_FLAGS.iter().chain(&PATCH_FLAGS).map(OsStr::new));
        args.extend([OsStr::new("--"), temp.0.as_os_str(), after.as_os_str()]);
        let ran = self.run(args)?;
        let command = ran.command.clone();
        // `--no-index` exits 1 when the files differ, and also when it cannot
        // read one, which leaves stdout empty and says why on stderr.
        let unreadable = ran.output.stdout.is_empty() && !ran.output.stderr.is_empty();
        match ran.code() {
            Some(0) => Ok(Vec::new()),
            Some(1) if !unreadable => parse_hunks(&ran.output.stdout)
                .map_err(|output| GitError::Unexpected { command, output }),
            _ => Err(ran.failed()),
        }
    }

    /// The bytes Git stores for `path` at `commit`, with no filter or
    /// textconv applied.
    pub fn blob(
        &self,
        commit: &CommitId,
        path: &Path,
    ) -> Result<Vec<u8>, GitError> {
        self.run(blob_args(commit, path))?.bytes()
    }

    /// The first [`BINARY_PROBE`] bytes of a blob, read without holding the
    /// rest in memory.
    fn blob_prefix(
        &self,
        commit: &CommitId,
        path: &Path,
    ) -> Result<Vec<u8>, GitError> {
        let args = blob_args(commit, path);
        let command = describe(&args);
        let mut git = self::command(self.program, &self.root);
        git.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = git
            .spawn()
            .map_err(|e| spawn_error(&e, &self.root, command.clone()))?;
        read_prefix(child, command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use tempfile::TempDir;

    const MISSING: &str = "cargo-crap-no-such-git";

    fn sha(digit: char) -> CommitId {
        CommitId::parse(&digit.to_string().repeat(40)).expect("hex")
    }

    fn outside(dir: &TempDir) -> Repo {
        Repo {
            root: dir.path().to_path_buf(),
            program: GIT,
            objects: OnceLock::new(),
        }
    }

    #[test]
    fn a_missing_executable_is_git_missing() {
        let dir = TempDir::new().expect("temp dir");
        let err = Repo::open_with(MISSING, dir.path()).expect_err("no git");
        assert!(matches!(err, GitError::GitMissing), "{err:?}");
    }

    #[cfg(unix)]
    #[test]
    fn an_executable_that_cannot_start_is_a_failed_command() {
        let dir = TempDir::new().expect("temp dir");
        let err = Repo::open_with("/", dir.path()).expect_err("a directory cannot run");
        let GitError::Failed { command, stderr } = &err else {
            panic!("expected Failed, got {err:?}");
        };
        assert_eq!(command, "git rev-parse --show-toplevel");
        assert_ne!(stderr, "");
    }

    #[test]
    fn a_leading_dash_is_refused_before_git_runs() {
        let dir = TempDir::new().expect("temp dir");
        let repo = Repo {
            root: dir.path().to_path_buf(),
            program: MISSING,
            objects: OnceLock::new(),
        };
        let err = repo.resolve_commit("-x").expect_err("leading dash");
        assert!(
            matches!(&err, GitError::OptionLikeRevision { rev } if rev == "-x"),
            "{err:?}"
        );
        let err = repo.resolve_commit("x-").expect_err("git is missing");
        assert!(matches!(err, GitError::GitMissing), "{err:?}");
    }

    #[test]
    fn a_failing_command_names_itself_and_its_stderr() {
        let dir = TempDir::new().expect("temp dir");
        let repo = outside(&dir);
        for err in [
            repo.is_dirty().expect_err("status outside a repo"),
            repo.head().expect_err("rev-parse outside a repo"),
            repo.resolve_commit("main")
                .expect_err("rev-parse outside a repo"),
            repo.merge_base(&sha('a'), &sha('b'))
                .expect_err("outside a repo"),
        ] {
            let GitError::Failed { command, stderr } = &err else {
                panic!("expected Failed, got {err:?}");
            };
            assert!(command.starts_with("git "), "{command}");
            assert_ne!(stderr.trim(), "");
            assert_eq!(
                err.to_string(),
                format!("{command} failed: {}", stderr.trim())
            );
        }
    }

    #[test]
    fn the_described_command_lists_the_arguments_after_git() {
        let args = [OsString::from("merge-base"), OsString::from("--all")];
        assert_eq!(describe(&args), "git merge-base --all");
        assert_eq!(describe(&[]), "git");
    }

    #[test]
    fn every_error_reads_as_a_sentence() {
        let cases = [
            (GitError::GitMissing, "git executable not found on PATH"),
            (
                GitError::NotAWorktree {
                    dir: PathBuf::from("/x"),
                    stderr: " fatal: nope\n".to_owned(),
                },
                "/x is not inside a Git worktree: fatal: nope",
            ),
            (
                GitError::NotAWorktree {
                    dir: PathBuf::from("/x"),
                    stderr: "\n".to_owned(),
                },
                "/x is not inside a Git worktree",
            ),
            (GitError::UnbornHead, "HEAD has no commit"),
            (
                GitError::OptionLikeRevision {
                    rev: "-m".to_owned(),
                },
                "revision -m must not start with -",
            ),
            (
                GitError::NotACommit {
                    rev: "nope".to_owned(),
                },
                "nope is not a commit",
            ),
            (
                GitError::ShallowHistory {
                    rev: sha('a'),
                    head: sha('b'),
                },
                &format!(
                    "no merge base of {} and {} in this shallow clone: check out with \
                     fetch-depth: 0 or run git fetch --deepen=<n>",
                    sha('a'),
                    sha('b')
                ),
            ),
            (
                GitError::UnrelatedHistories {
                    rev: sha('a'),
                    head: sha('b'),
                },
                &format!(
                    "no merge base of {} and {}: unrelated histories",
                    sha('a'),
                    sha('b')
                ),
            ),
            (
                GitError::Failed {
                    command: "git x".to_owned(),
                    stderr: String::new(),
                },
                "git x failed",
            ),
            (
                GitError::Unexpected {
                    command: "git x".to_owned(),
                    output: "odd".to_owned(),
                },
                "git x printed unexpected output: \"odd\"",
            ),
        ];
        for (err, expected) in cases {
            assert_eq!(err.to_string(), expected);
        }
    }

    fn ran(
        code: i32,
        stdout: &[u8],
    ) -> Ran {
        let scratch = TempDir::new().expect("temp dir");
        let status = isolate_git(&mut Command::new(GIT), scratch.path())
            .args(["-c", &format!("alias.exit=!exit {code}"), "exit"])
            .output()
            .expect("run git")
            .status;
        Ran {
            command: "git probe".to_owned(),
            output: Output {
                status,
                stdout: stdout.to_vec(),
                stderr: b"why\n".to_vec(),
            },
        }
    }

    #[test]
    fn every_command_drops_inherited_variables_that_redirect_or_reinterpret_git() {
        let git = command(GIT, Path::new("."));
        let removed: BTreeSet<&OsStr> = git
            .get_envs()
            .filter_map(|(name, value)| value.is_none().then_some(name))
            .collect();
        let expected: BTreeSet<&OsStr> = [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_REFERENCE_BACKEND",
            "GIT_SHALLOW_FILE",
            "GIT_GRAFT_FILE",
            "GIT_PREFIX",
            "GIT_IMPLICIT_WORK_TREE",
            "GIT_LITERAL_PATHSPECS",
            "GIT_GLOB_PATHSPECS",
            "GIT_NOGLOB_PATHSPECS",
            "GIT_ICASE_PATHSPECS",
            "GIT_DIFF_OPTS",
        ]
        .into_iter()
        .map(OsStr::new)
        .collect();
        assert_eq!(removed, expected);
    }

    #[test]
    fn output_that_is_not_a_commit_or_utf8_is_unexpected() {
        let err = ran(0, b"HEAD\n").commit().expect_err("not a hash");
        assert!(
            matches!(&err, GitError::Unexpected { command, output } if command == "git probe" && output == "HEAD"),
            "{err:?}"
        );
        let err = ran(0, b"\xff\n").stdout().expect_err("not utf-8");
        assert!(
            matches!(&err, GitError::Unexpected { output, .. } if output == "\u{fffd}\n"),
            "{err:?}"
        );
    }

    #[test]
    fn a_line_drops_one_final_newline() {
        assert_eq!(ran(0, b"a b\n").line().expect("line"), "a b");
        assert_eq!(ran(0, b"a\n\n").line().expect("line"), "a\n");
        assert_eq!(ran(0, b"a").line().expect("line"), "a");
    }

    #[test]
    fn a_nonzero_exit_fails_with_its_stderr() {
        let err = ran(3, b"").stdout().expect_err("exit 3");
        assert!(
            matches!(&err, GitError::Failed { command, stderr } if command == "git probe" && stderr == "why\n"),
            "{err:?}"
        );
        assert_eq!(ran(3, b"").code(), Some(3));
    }

    #[test]
    fn a_temp_file_skips_names_already_taken_and_is_removed_on_drop() {
        let dir = TempDir::new().expect("temp dir");
        for n in 0..5 {
            fs::write(dir.path().join(temp_name(n)), "taken").expect("taken");
        }
        let next = AtomicU64::new(0);
        let temp = TempFile::in_dir(dir.path(), &next, b"base").expect("temp file");
        assert_eq!(temp.0, dir.path().join(temp_name(5)));
        assert_eq!(fs::read(&temp.0).expect("read"), b"base");
        assert_eq!(
            fs::read(dir.path().join(temp_name(0))).expect("read"),
            b"taken"
        );
        let path = temp.0.clone();
        drop(temp);
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_temp_file_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new().expect("temp dir");
        let temp = TempFile::in_dir(dir.path(), &AtomicU64::new(0), b"base").expect("temp file");
        let mode = fs::metadata(&temp.0)
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_temp_file_in_a_missing_directory_fails_at_once() {
        let dir = TempDir::new().expect("temp dir");
        let next = AtomicU64::new(0);
        let err = TempFile::in_dir(&dir.path().join("absent"), &next, b"").expect_err("no dir");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert_eq!(next.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_temp_file_gives_up_when_every_name_is_taken() {
        let dir = TempDir::new().expect("temp dir");
        for n in 0..TEMP_ATTEMPTS as u64 {
            fs::write(dir.path().join(temp_name(n)), "").expect("taken");
        }
        let next = AtomicU64::new(0);
        let err = TempFile::in_dir(dir.path(), &next, b"").expect_err("exhausted");
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(next.load(Ordering::Relaxed), TEMP_ATTEMPTS as u64);
        assert!(TempFile::with(b"").is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_reaped_child_is_gone_once_dropped() {
        let child = Command::new("sleep").arg("30").spawn().expect("sleep");
        let pid = child.id().to_string();
        drop(Reaped(child));
        let alive = Command::new("kill")
            .args(["-0", &pid])
            .stderr(Stdio::null())
            .status()
            .expect("kill -0");
        assert!(!alive.success());
    }

    #[test]
    fn merge_base_all_must_list_a_commit() {
        assert_eq!(
            best_ancestors("git m".to_owned(), "a\nb\n".to_owned()).expect("two"),
            2
        );
        let err = best_ancestors("git m".to_owned(), String::new()).expect_err("none");
        assert!(
            matches!(&err, GitError::Unexpected { command, output } if command == "git m" && output.is_empty()),
            "{err:?}"
        );
    }

    /// Inherited variables a fixture's `git` drops: repository overrides,
    /// config injected by the caller, an attribute source, defaults for new
    /// repositories, and namespace, pathspec, replace-object, index-version,
    /// external-diff, ceiling, shallow and graft settings.
    const FIXTURE_GIT_OVERRIDES: [&str; 24] = [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_REFERENCE_BACKEND",
        "GIT_CONFIG",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GIT_ATTR_SOURCE",
        "GIT_DEFAULT_HASH",
        "GIT_DEFAULT_REF_FORMAT",
        "GIT_NAMESPACE",
        "GIT_LITERAL_PATHSPECS",
        "GIT_GLOB_PATHSPECS",
        "GIT_NOGLOB_PATHSPECS",
        "GIT_ICASE_PATHSPECS",
        "GIT_NO_REPLACE_OBJECTS",
        "GIT_INDEX_VERSION",
        "GIT_EXTERNAL_DIFF",
        "GIT_CEILING_DIRECTORIES",
        "GIT_SHALLOW_FILE",
        "GIT_GRAFT_FILE",
    ];

    /// Makes a fixture's `git` read no user, system, template or inherited
    /// config, no system or user attributes and no user excludes file.
    /// `scratch` must outlive the command.
    fn isolate_git<'a>(
        git: &'a mut Command,
        scratch: &Path,
    ) -> &'a mut Command {
        let template = scratch.join("git-isolation-template");
        fs::create_dir_all(&template).expect("template dir");
        // Never created, so Git reads each as empty.
        let absent = scratch.join("git-isolation-absent");
        for name in FIXTURE_GIT_OVERRIDES {
            git.env_remove(name);
        }
        git.env("GIT_CONFIG_GLOBAL", absent.join("config"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_TEMPLATE_DIR", template)
            .env("GIT_CONFIG_COUNT", "3")
            .env("GIT_CONFIG_KEY_0", "core.excludesFile")
            .env("GIT_CONFIG_VALUE_0", absent.join("ignore"))
            .env("GIT_CONFIG_KEY_1", "core.attributesFile")
            .env("GIT_CONFIG_VALUE_1", absent.join("attributes"))
            // A host's file-system monitor would add a round trip to every fixture command.
            .env("GIT_CONFIG_KEY_2", "core.fsmonitor")
            .env("GIT_CONFIG_VALUE_2", "false")
    }

    /// The overrides from `GIT_NAMESPACE` on leave no other trace in the probe,
    /// so it reads them from the environment Git hands an alias.
    const UNSET_ONLY: &[&str] = FIXTURE_GIT_OVERRIDES.split_at(13).1;

    /// The lines of `output` that assign one of `names`.
    fn assignments(
        output: &str,
        names: &[&str],
    ) -> String {
        output
            .lines()
            .filter(|line| {
                line.split_once('=')
                    .is_some_and(|(name, _)| names.contains(&name))
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Every route by which a caller's environment reaches Git, each aimed at
    /// something a fixture must not see: a marker key in every config source,
    /// a failing signer, a `*.rs` ignore, a `hostile` attribute, repository
    /// and attribute-source overrides that do not exist, namespace, pathspec,
    /// replace-object, index-version, external-diff, ceiling, shallow and graft settings,
    /// and sha256 and reftable defaults for new repositories.
    fn hostile_git_env(dir: &Path) -> Vec<(&'static str, OsString)> {
        fs::create_dir_all(dir.join("xdg/git")).expect("xdg dir");
        fs::create_dir_all(dir.join("template")).expect("template dir");
        for source in ["global", "system", "config", "template/config"] {
            let config = format!(
                "[fixture]\n\thostile = {source}\n[commit]\n\tgpgsign = true\n[gpg]\n\tprogram = false\n"
            );
            fs::write(dir.join(source), config).expect("config");
        }
        fs::write(dir.join("xdg/git/ignore"), "*.rs\n").expect("ignore");
        fs::write(dir.join("xdg/git/attributes"), "* hostile\n").expect("attributes");
        let path = |name: &str| dir.join(name).into_os_string();
        vec![
            ("GIT_CONFIG_GLOBAL", path("global")),
            ("GIT_CONFIG_SYSTEM", path("system")),
            ("GIT_CONFIG", path("config")),
            ("XDG_CONFIG_HOME", path("xdg")),
            ("GIT_TEMPLATE_DIR", path("template")),
            ("GIT_DIR", path("elsewhere.git")),
            ("GIT_WORK_TREE", dir.into()),
            ("GIT_INDEX_FILE", path("index")),
            ("GIT_COMMON_DIR", path("common")),
            ("GIT_OBJECT_DIRECTORY", path("objects")),
            ("GIT_ALTERNATE_OBJECT_DIRECTORIES", path("alternates")),
            ("GIT_REFERENCE_BACKEND", "no-such-backend".into()),
            ("GIT_ATTR_SOURCE", "no-such-tree".into()),
            ("GIT_DEFAULT_HASH", "sha256".into()),
            ("GIT_DEFAULT_REF_FORMAT", "reftable".into()),
            ("GIT_NAMESPACE", "hostile".into()),
            ("GIT_LITERAL_PATHSPECS", "1".into()),
            ("GIT_GLOB_PATHSPECS", "1".into()),
            ("GIT_NOGLOB_PATHSPECS", "1".into()),
            ("GIT_ICASE_PATHSPECS", "1".into()),
            ("GIT_NO_REPLACE_OBJECTS", "1".into()),
            ("GIT_INDEX_VERSION", "4".into()),
            ("GIT_EXTERNAL_DIFF", "false".into()),
            ("GIT_CEILING_DIRECTORIES", path("ceiling")),
            ("GIT_SHALLOW_FILE", path("shallow")),
            ("GIT_GRAFT_FILE", path("graft")),
            ("GIT_CONFIG_NOSYSTEM", "0".into()),
            (
                "GIT_CONFIG_PARAMETERS",
                "'fixture.hostile'='parameters' 'commit.gpgsign'='true' 'gpg.program'='false'"
                    .into(),
            ),
        ]
    }

    #[test]
    fn fixture_git_sees_nothing_the_callers_environment_sets() {
        let dir = TempDir::new().expect("temp dir");
        let hostile = hostile_git_env(&dir.path().join("hostile"));
        let probe = dir.path().join("probe");
        fs::create_dir(&probe).expect("probe dir");
        let git = |args: &[&str]| {
            let mut command = Command::new("git");
            command.envs(hostile.iter().cloned());
            let out = isolate_git(&mut command, dir.path())
                .current_dir(&probe)
                .args(args)
                .output()
                .expect("git");
            let mut seen = String::from_utf8_lossy(&out.stdout).into_owned();
            seen.push_str(&String::from_utf8_lossy(&out.stderr));
            seen.trim().to_owned()
        };
        let init = git(&["init", "-q"]);
        fs::write(probe.join("x.rs"), "").expect("x.rs");
        let seen = [
            ("init", init),
            ("config", git(&["config", "--get-all", "fixture.hostile"])),
            ("hash", git(&["rev-parse", "--show-object-format"])),
            ("reftable", probe.join(".git/reftable").exists().to_string()),
            (
                "repository here",
                (probe.join(".git").is_dir() && !dir.path().join("hostile/elsewhere.git").exists())
                    .to_string(),
            ),
            // Read from the listing: Git before 2.42 refuses `git var GIT_ATTR_SYSTEM`,
            // and its listing has no such line, so there the row checks nothing.
            (
                "system attributes",
                assignments(&git(&["var", "-l"]), &["GIT_ATTR_SYSTEM"]),
            ),
            (
                "exported",
                assignments(&git(&["-c", "alias.env=!env", "env"]), UNSET_ONLY),
            ),
            ("fsmonitor", git(&["config", "core.fsmonitor"])),
            ("ignored", git(&["check-ignore", "x.rs"])),
            ("attribute", git(&["check-attr", "hostile", "--", "x.rs"])),
            (
                "commit",
                git(&[
                    "-c",
                    "user.name=f",
                    "-c",
                    "user.email=f@e",
                    "commit",
                    "-q",
                    "--allow-empty",
                    "-m",
                    "probe",
                ]),
            ),
        ];
        let expected = [
            ("init", ""),
            ("config", ""),
            ("hash", "sha1"),
            ("reftable", "false"),
            ("repository here", "true"),
            ("system attributes", ""),
            ("exported", ""),
            ("fsmonitor", "false"),
            ("ignored", ""),
            ("attribute", "x.rs: hostile: unspecified"),
            ("commit", ""),
        ]
        .map(|(name, value)| (name, value.to_owned()));
        assert_eq!(seen, expected);
    }

    fn committed(files: &[(&str, &[u8])]) -> (TempDir, Repo, CommitId) {
        let dir = TempDir::new().expect("temp dir");
        let root = dir.path().join("repo");
        fs::create_dir(&root).expect("repo dir");
        for (path, bytes) in files {
            fs::write(root.join(path), bytes).expect("file");
        }
        for args in [
            &["init", "-q"][..],
            &["add", "-A"],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-m",
                "B",
            ],
        ] {
            let status = isolate_git(&mut Command::new(GIT), dir.path())
                .args(args)
                .current_dir(&root)
                .status()
                .expect("git");
            assert!(status.success(), "git {args:?}");
        }
        let repo = Repo::open(&root).expect("open");
        let head = repo.head().expect("head");
        (dir, repo, head)
    }

    #[test]
    fn a_blob_prefix_holds_at_most_the_probe_length() {
        let big = vec![b'x'; BINARY_PROBE * 3];
        let (_dir, repo, head) = committed(&[("big", &big), ("empty", b""), ("small", b"ab")]);
        assert_eq!(
            repo.blob_prefix(&head, Path::new("big"))
                .expect("big")
                .len(),
            BINARY_PROBE
        );
        assert_eq!(
            repo.blob_prefix(&head, Path::new("small")).expect("small"),
            b"ab"
        );
        assert_eq!(
            repo.blob_prefix(&head, Path::new("empty")).expect("empty"),
            b""
        );
        let err = repo
            .blob_prefix(&head, Path::new("absent"))
            .expect_err("absent");
        let GitError::Failed { command, stderr } = &err else {
            panic!("expected Failed, got {err:?}");
        };
        assert!(command.starts_with("git cat-file blob "), "{command}");
        assert!(command.ends_with(":absent"), "{command}");
        assert_ne!(stderr.trim(), "");
    }

    #[cfg(unix)]
    fn shell(script: &str) -> Child {
        Command::new("sh")
            .args(["-c", script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("sh")
    }

    #[cfg(unix)]
    #[test]
    fn a_prefix_is_read_while_the_child_fills_stderr_first() {
        let child = shell("head -c 200000 /dev/zero >&2; printf blob");
        assert_eq!(
            read_prefix(child, "probe".to_owned()).expect("blob"),
            b"blob"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_short_prefix_from_a_failing_child_is_a_failure() {
        let child = shell("printf part; echo boom >&2; exit 3");
        let err = read_prefix(child, "probe".to_owned()).expect_err("exit 3");
        assert!(
            matches!(&err, GitError::Failed { command, stderr } if command == "probe" && stderr == "boom\n"),
            "{err:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_full_prefix_stops_a_child_that_keeps_running() {
        let started = std::time::Instant::now();
        let child = shell("head -c 9000 /dev/zero; exec sleep 5");
        let prefix = read_prefix(child, "probe".to_owned()).expect("prefix");
        assert_eq!(prefix.len(), BINARY_PROBE);
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
    }

    #[test]
    fn a_change_with_no_side_has_no_hunks() {
        let (_dir, repo, head) = committed(&[("a", b"a\n")]);
        fs::write(repo.root().join("a"), "b\n").expect("edit");
        for untracked in [false, true] {
            let change = Change {
                status: ChangeStatus::Modified,
                old: None,
                new: None,
                untracked,
            };
            assert_eq!(repo.hunks(&head, &change).expect("hunks"), []);
        }
    }

    fn record(
        status: u8,
        old: u32,
        new: u32,
        paths: &[&str],
    ) -> RawRecord {
        RawRecord {
            status,
            old_mode: Mode(old),
            new_mode: Mode(new),
            paths: paths.iter().map(|p| (*p).to_owned()).collect(),
        }
    }

    #[test]
    fn raw_records_read_their_modes_status_and_paths() {
        let raw = ":100644 100755 aaaa 0000 M\0src/a.ts\0\
                   :100644 100644 aaaa bbbb R080\0old.ts\0new.ts\0\
                   :000000 120000 0000 cccc A\0link\0";
        assert_eq!(
            parse_raw(raw).expect("raw"),
            [
                record(b'M', 0o100_644, 0o100_755, &["src/a.ts"]),
                record(b'R', 0o100_644, 0o100_644, &["old.ts", "new.ts"]),
                record(b'A', 0, 0o120_000, &["link"]),
            ]
        );
        assert_eq!(
            parse_raw(":100644 100644 a b C075\0x\0y\0").expect("copy"),
            [record(b'C', 0o100_644, 0o100_644, &["x", "y"])]
        );
        assert_eq!(parse_raw("").expect("empty"), []);
    }

    #[test]
    fn a_malformed_raw_record_is_refused_with_its_header() {
        for (raw, header) in [
            (":100644 100644 a b R100\0only\0", ":100644 100644 a b R100"),
            (":100644 100644 a b M\0", ":100644 100644 a b M"),
            (":100644 100644 a b M", ":100644 100644 a b M"),
            ("100644 100644 a b M\0x\0", "100644 100644 a b M"),
            (":10064 100644 a b M\0x\0", ":10064 100644 a b M"),
            (":100644 1006440 a b M\0x\0", ":100644 1006440 a b M"),
            (":100648 100644 a b M\0x\0", ":100648 100644 a b M"),
            (":100644 100644 a b\0x\0", ":100644 100644 a b"),
            (":100644 100644 a b \0x\0", ":100644 100644 a b "),
            (":+10644 100644 a b M\0x\0", ":+10644 100644 a b M"),
        ] {
            assert_eq!(parse_raw(raw), Err(header.to_owned()), "{raw:?}");
        }
    }

    #[test]
    fn only_regular_modes_are_regular() {
        assert!(Mode::REGULAR.is_regular());
        assert!(Mode::EXECUTABLE.is_regular());
        assert!(!Mode::SYMLINK.is_regular());
        assert!(!Mode::GITLINK.is_regular());
        assert!(!Mode(0o100_600).is_regular());
    }

    #[test]
    fn a_nul_counts_only_in_the_first_8000_bytes() {
        let mut bytes = vec![b'x'; BINARY_PROBE + 1];
        assert!(!has_nul(&bytes));
        bytes[BINARY_PROBE] = 0;
        assert!(!has_nul(&bytes));
        bytes[BINARY_PROBE - 1] = 0;
        assert!(has_nul(&bytes));
        assert!(has_nul(b"\0"));
        assert!(!has_nul(b""));
    }

    #[test]
    fn a_working_file_is_read_up_to_the_probe_length() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("big");
        fs::write(&path, vec![b'x'; BINARY_PROBE * 2]).expect("write");
        assert_eq!(file_prefix(&path).expect("read").len(), BINARY_PROBE);
        assert!(file_prefix(&dir.path().join("absent")).is_err());
    }

    #[test]
    fn a_directory_has_the_gitlink_mode() {
        let dir = TempDir::new().expect("temp dir");
        let meta = fs::symlink_metadata(dir.path()).expect("metadata");
        assert_eq!(mode_of(&meta), Mode::GITLINK);
    }

    #[test]
    fn hunk_headers_read_omitted_counts_as_one() {
        let hunk = |a, b, c, d| Hunk {
            base_start: a,
            base_count: b,
            head_start: c,
            head_count: d,
        };
        for (line, expected) in [
            (&b"@@ -3 +3 @@ b"[..], hunk(3, 1, 3, 1)),
            (b"@@ -2,0 +3,2 @@", hunk(2, 0, 3, 2)),
            (b"@@ -1,5 +0,0 @@", hunk(1, 5, 0, 0)),
            (b"@@ -12,3 +40 @@ fn x() {", hunk(12, 3, 40, 1)),
        ] {
            assert_eq!(parse_hunk_header(line), Some(expected));
        }
    }

    #[test]
    fn malformed_hunk_headers_are_refused() {
        for line in [
            &b"@@ -3 +3"[..],
            b"@@ -3 +3 @",
            b"@@ -3 +3@@",
            b"@@ -3 3 @@",
            b"@@ 3 +3 @@",
            b"@@ -3, +3 @@",
            b"@@ -,1 +3 @@",
            b"@@ -x +3 @@",
            b"@@ -3 +3,y @@",
            b"@@ -3 +-3 @@",
            b"@@ -3 +99999999999 @@",
            b"@@ - +3 @@",
            b"@@ -3 +3,1,1 @@",
            b"@@ -1 +1 @@garbage",
            b"@@ -1 +1 @@@",
        ] {
            assert_eq!(
                parse_hunk_header(line),
                None,
                "{}",
                String::from_utf8_lossy(line)
            );
        }
    }

    #[test]
    fn a_patch_yields_every_header_and_refuses_a_bad_one() {
        let patch = b"diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-@@ -9 +9 @@\n+a\n@@ -4,0 +5 @@\n+b";
        let hunks = parse_hunks(patch).expect("patch");
        assert_eq!(
            hunks
                .iter()
                .map(|h| (h.base_start, h.base_count, h.head_start, h.head_count))
                .collect::<Vec<_>>(),
            [(1, 1, 1, 1), (4, 0, 5, 1)]
        );
        assert_eq!(parse_hunks(b"@@ -1 +x @@\n"), Err("@@ -1 +x @@".to_owned()));
    }

    #[test]
    fn unmerged_listings_give_distinct_sorted_paths() {
        let listing = "100644 aa 1\tsrc/z.ts\x00100644 bb 2\tsrc/z.ts\x00100644 cc 3\tsrc/a b.ts\0";
        assert_eq!(
            parse_unmerged(listing).expect("listing"),
            [PathBuf::from("src/a b.ts"), PathBuf::from("src/z.ts")]
        );
        assert_eq!(parse_unmerged("").expect("empty"), Vec::<PathBuf>::new());
        assert_eq!(
            parse_unmerged("100644 aa 1 x\0"),
            Err("100644 aa 1 x".to_owned())
        );
    }

    #[test]
    fn a_raw_record_outside_the_five_statuses_is_unexpected() {
        let dir = TempDir::new().expect("temp dir");
        let repo = outside(&dir);
        for status in *b"UCX" {
            let err = repo
                .change(
                    &sha('a'),
                    &record(status, 0o100_644, 0o100_644, &["a", "b"]),
                    "git diff",
                )
                .expect_err("not a change");
            assert!(
                matches!(&err, GitError::Unexpected { command, output } if command == "git diff" && *output == format!("{} a b", char::from(status))),
                "{err:?}"
            );
        }
    }

    #[test]
    fn an_io_error_names_its_path_and_cause() {
        let err = io_error(Path::new("/x/y"))(io::ErrorKind::NotFound.into());
        assert_eq!(
            err.to_string(),
            format!("/x/y: {}", io::Error::from(io::ErrorKind::NotFound))
        );
        assert!(std::error::Error::source(&err).is_some());
        assert!(std::error::Error::source(&GitError::UnbornHead).is_none());
    }

    fn scratch_in(
        dir: &Path,
        next: &AtomicU64,
    ) -> io::Result<Scratch> {
        Scratch::in_dir(dir, next, Path::new("/objects"))
    }

    #[test]
    fn a_scratch_store_skips_names_already_taken_and_is_removed_on_drop() {
        let dir = TempDir::new().expect("temp dir");
        for n in 0..5 {
            fs::create_dir(dir.path().join(scratch_name(n))).expect("taken");
        }
        let next = AtomicU64::new(0);
        let scratch = scratch_in(dir.path(), &next).expect("scratch");
        assert_eq!(scratch.dir, dir.path().join(scratch_name(5)));
        assert!(scratch.dir.is_dir());
        fs::create_dir_all(scratch.dir.join("ab")).expect("fan-out dir");
        fs::write(scratch.dir.join("ab/cdef"), "object").expect("object");
        let path = scratch.dir.clone();
        drop(scratch);
        assert!(!path.exists());
        assert!(dir.path().join(scratch_name(0)).is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn a_scratch_store_is_open_to_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new().expect("temp dir");
        let scratch = scratch_in(dir.path(), &AtomicU64::new(0)).expect("scratch");
        let mode = fs::metadata(&scratch.dir)
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn a_scratch_store_in_a_missing_directory_fails_at_once() {
        let dir = TempDir::new().expect("temp dir");
        let next = AtomicU64::new(0);
        let err = scratch_in(&dir.path().join("absent"), &next).expect_err("no dir");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert_eq!(next.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_scratch_store_gives_up_when_every_name_is_taken() {
        let dir = TempDir::new().expect("temp dir");
        for n in 0..TEMP_ATTEMPTS as u64 {
            fs::create_dir(dir.path().join(scratch_name(n))).expect("taken");
        }
        let next = AtomicU64::new(0);
        let err = scratch_in(dir.path(), &next).expect_err("exhausted");
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(next.load(Ordering::Relaxed), TEMP_ATTEMPTS as u64);
        assert!(Scratch::new(Path::new("/objects")).is_ok());
    }

    #[test]
    fn a_scratch_command_points_git_at_the_store_and_borrows_the_repository_objects() {
        let dir = TempDir::new().expect("temp dir");
        let scratch = scratch_in(dir.path(), &AtomicU64::new(0)).expect("scratch");
        let git = scratch.command(GIT, Path::new("."));
        let set: HashMap<&OsStr, Option<&OsStr>> = git.get_envs().collect();
        assert_eq!(
            set[OsStr::new("GIT_OBJECT_DIRECTORY")],
            Some(scratch.dir.as_os_str())
        );
        assert_eq!(
            set[OsStr::new("GIT_ALTERNATE_OBJECT_DIRECTORIES")],
            Some(OsStr::new("\"/objects\""))
        );
        assert_eq!(set[OsStr::new("GIT_DIR")], None);
    }

    #[test]
    fn an_alternate_is_one_quoted_entry_with_quotes_and_backslashes_escaped() {
        assert_eq!(
            quoted_alternate(Path::new("/r:o;o\"t\\x/objects")),
            OsString::from("\"/r:o;o\\\"t\\\\x/objects\"")
        );
        assert_eq!(quoted_alternate(Path::new("")), OsString::from("\"\""));
    }

    #[test]
    fn the_object_directory_is_asked_for_once() {
        let dir = TempDir::new().expect("temp dir");
        let mut repo = outside(&dir);
        repo.program = MISSING;
        assert!(matches!(repo.objects(), Err(GitError::GitMissing)));
        repo.objects
            .set(PathBuf::from("/cached"))
            .expect("empty cache");
        assert_eq!(repo.objects().expect("cached"), Path::new("/cached"));
    }

    /// A `git` that logs each argument list before running the real one.
    #[cfg(unix)]
    fn logging_git(dir: &Path) -> (&'static str, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let log = dir.join("git.log");
        let script = dir.join("git");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec git \"$@\"\n",
                log.display()
            ),
        )
        .expect("script");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod");
        let program = script.to_str().expect("utf-8 temp path").to_owned();
        (Box::leak(program.into_boxed_str()), log)
    }

    /// The Git commands `run` started, by subcommand, and the log cleared.
    /// A hash that converts at a path is marked `hash-object --path`.
    #[cfg(unix)]
    fn commands_of(
        log: &Path,
        run: impl FnOnce(),
    ) -> Vec<String> {
        let _ = fs::remove_file(log);
        run();
        let calls = fs::read_to_string(log).unwrap_or_default();
        calls
            .lines()
            .map(|line| {
                let words: Vec<&str> = line.split(' ').collect();
                let at = words
                    .iter()
                    .position(|w| ["diff", "hash-object", "rev-parse", "cat-file"].contains(w))
                    .unwrap_or_else(|| panic!("no subcommand in {line}"));
                if words.iter().any(|w| w.starts_with("--path=")) {
                    format!("{} --path", words[at])
                } else {
                    words[at].to_owned()
                }
            })
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn a_pair_runs_git_only_for_the_hunks_it_has() {
        use std::os::unix::fs::PermissionsExt;
        let three = b"a\nb\nc\n";
        let (dir, repo, head) = committed(&[
            (".gitattributes", b"e.ts filter=cr\n"),
            ("a.ts", three),
            ("b.ts", three),
            ("c.ts", three),
            ("d.ts", three),
            ("e.ts", three),
        ]);
        repo.run(["config", "filter.cr.clean", "tr '\\015' '\\012'"])
            .expect("config")
            .bytes()
            .expect("filter");
        let (program, log) = logging_git(dir.path());
        let repo = Repo { program, ..repo };
        for name in ["a.ts", "c.ts"] {
            fs::write(repo.root().join(name), "a\nB\nc\n").expect("edit");
        }
        fs::write(repo.root().join("e.ts"), "a\rB\nc\n").expect("split edit");
        fs::set_permissions(repo.root().join("b.ts"), fs::Permissions::from_mode(0o755))
            .expect("chmod");
        repo.run(["rm", "-q", "--cached", "c.ts", "d.ts"])
            .expect("rm --cached")
            .bytes()
            .expect("untracked");
        let changes = repo.changes(&head).expect("changes");
        let named = |name: &str| {
            changes
                .iter()
                .find(|c| c.new.as_ref().is_some_and(|s| s.path == Path::new(name)))
                .expect(name)
        };
        let edited = [hunk(2, 1, 2, 1)];
        let cost = |name: &str, hunks: &[Hunk]| {
            commands_of(&log, || {
                assert_eq!(
                    repo.hunks(&head, named(name)).expect("hunks"),
                    hunks,
                    "{name}"
                );
            })
        };
        assert_eq!(cost("b.ts", &[]), ["diff"]);
        assert_eq!(cost("a.ts", &edited), ["diff", "cat-file"]);
        let split = [hunk(2, 1, 1, 1)];
        assert_eq!(
            cost("e.ts", &split),
            [
                "diff",
                "cat-file",
                "rev-parse",
                "hash-object",
                "hash-object",
                "diff"
            ]
        );
        assert_eq!(
            cost("e.ts", &split),
            ["diff", "cat-file", "hash-object", "hash-object", "diff"]
        );
        assert_eq!(
            cost("c.ts", &edited),
            ["hash-object --path", "diff", "hash-object"]
        );
        assert_eq!(cost("d.ts", &[]), ["hash-object --path", "diff"]);
    }

    fn edit(
        hunk: Hunk,
        added: &[&'static [u8]],
    ) -> Edit<'static> {
        Edit {
            hunk,
            added: added.to_vec(),
        }
    }

    #[test]
    fn a_patch_is_read_by_its_counts() {
        let patch = b"diff --git a/x b/x\nindex 1..2 100644\n--- a/x\n+++ b/x\n\
            @@ -1 +1,2 @@\n-a\n+++ x\n+b\n@@ -3,0 +5 @@ heading\n+z\n\
            \\ No newline at end of file\n";
        assert_eq!(
            parse_patch(patch).expect("patch"),
            [
                edit(hunk(1, 1, 1, 2), &[b"++ x\n", b"b\n"]),
                edit(hunk(3, 0, 5, 1), &[b"z"]),
            ]
        );
        let unterminated_base = b"@@ -2 +2 @@\n-b\n\\ No newline at end of file\n+B\n";
        assert_eq!(
            parse_patch(unterminated_base).expect("patch"),
            [edit(hunk(2, 1, 2, 1), &[b"B\n"])]
        );
        assert_eq!(parse_patch(b"").expect("empty"), []);
    }

    #[test]
    fn a_patch_with_two_files_or_a_hunk_that_disagrees_with_its_counts_is_refused() {
        for (patch, refused) in [
            (
                &b"diff --git a/x b/x\ndiff --git a/y b/y\n"[..],
                "diff --git a/y b/y\n",
            ),
            (b"@@ -1 +1 @@\n-a\n", "@@ -1 +1 @@"),
            (b"@@ -1 +1 @@\n-a\n-b\n", "-b\n"),
            (b"@@ -1 +1 @@\n+a\n+b\n", "+b\n"),
            (b"@@ -1 +1 @@\n a\n", " a\n"),
            (b"@@ -x +1 @@\n", "@@ -x +1 @@"),
        ] {
            assert_eq!(parse_patch(patch), Err(refused.to_owned()), "{refused}");
        }
    }

    #[test]
    fn rebuilding_applies_each_hunk_to_the_base() {
        let base = b"a\nb\nc\nd";
        for (edits, head) in [
            (
                vec![edit(hunk(0, 0, 1, 1), &[b"x\n"])],
                &b"x\na\nb\nc\nd"[..],
            ),
            (vec![edit(hunk(1, 1, 0, 0), &[])], b"b\nc\nd"),
            (vec![edit(hunk(4, 1, 4, 1), &[b"D\n"])], b"a\nb\nc\nD\n"),
            (vec![edit(hunk(4, 0, 5, 1), &[b"e"])], b"a\nb\nc\nde"),
            (
                vec![
                    edit(hunk(2, 0, 3, 1), &[b"x\n"]),
                    edit(hunk(3, 1, 4, 1), &[b"C\n"]),
                ],
                b"a\nb\nx\nC\nd",
            ),
        ] {
            assert_eq!(rebuild(base, &edits).as_deref(), Some(head), "{edits:?}");
        }
        assert_eq!(
            rebuild(b"", &[edit(hunk(0, 0, 1, 2), &[b"x\n", b"y"])]).as_deref(),
            Some(&b"x\ny"[..])
        );
        for edits in [
            vec![edit(hunk(3, 1, 3, 0), &[]), edit(hunk(1, 1, 1, 0), &[])],
            vec![edit(hunk(2, 1, 2, 0), &[]), edit(hunk(2, 1, 2, 0), &[])],
            vec![edit(hunk(4, 2, 4, 0), &[])],
            vec![edit(hunk(5, 0, 5, 1), &[b"x"])],
            vec![edit(hunk(0, 1, 0, 0), &[])],
        ] {
            assert_eq!(rebuild(base, &edits), None, "{edits:?}");
        }
    }

    #[test]
    fn lines_match_when_only_a_cr_before_a_line_feed_differs() {
        assert!(same_lines(b"a\r\nb\n", b"a\nb\r\n"));
        assert!(same_lines(b"a\nb", b"a\nb"));
        assert!(same_lines(b"", b""));
        for (a, b) in [
            (&b"a\r"[..], &b"a"[..]),
            (b"a\n", b"a"),
            (b"a\nb\n", b"a\n"),
            (b"a\r\r\n", b"a\n"),
            (b"a\n", b"b\n"),
        ] {
            assert!(!same_lines(a, b), "{a:?} {b:?}");
            assert!(!same_lines(b, a), "{b:?} {a:?}");
        }
    }

    fn text() -> impl proptest::strategy::Strategy<Value = String> {
        use proptest::strategy::Strategy;
        let line = proptest::sample::select(
            &["a", "b", "a\r", "++ b", "--- a", "\\ x", "@@ -1 +1 @@", ""][..],
        );
        (proptest::collection::vec(line, 0..7), proptest::bool::ANY).prop_map(|(lines, end)| {
            let mut text = lines.join("\n");
            if end && !text.is_empty() {
                text.push('\n');
            }
            text
        })
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(48))]
        #[test]
        fn a_patch_and_its_base_rebuild_the_head_git_compared(base in text(), head in text()) {
            let dir = TempDir::new().expect("temp dir");
            fs::write(dir.path().join("base"), &base).expect("base");
            fs::write(dir.path().join("head"), &head).expect("head");
            let out = isolate_git(&mut Command::new(GIT), dir.path())
                .args(["-c", "core.autocrlf=false", "diff", "--no-index"])
                .args(OUTPUT_FLAGS)
                .args(PATCH_FLAGS)
                .args(["--", "base", "head"])
                .current_dir(dir.path())
                .output()
                .expect("git diff --no-index");
            let edits = parse_patch(&out.stdout).expect("patch");
            proptest::prop_assert_eq!(rebuild(base.as_bytes(), &edits), Some(head.into_bytes()));
        }
    }

    fn hunk(
        base_start: u32,
        base_count: u32,
        head_start: u32,
        head_count: u32,
    ) -> Hunk {
        Hunk {
            base_start,
            base_count,
            head_start,
            head_count,
        }
    }

    #[test]
    fn remapping_follows_the_alignment_of_each_spec_row() {
        // "a" CR "A" after base line 1 and "f" appended, with raw line 1
        // holding the two converted lines "a" and "A".
        let split = [hunk(1, 1, 1, 2)];
        assert_eq!(
            remap(vec![hunk(1, 0, 2, 1), hunk(5, 0, 7, 1)], &split),
            [hunk(1, 0, 1, 1), hunk(5, 0, 6, 1)]
        );
        assert_eq!(remap(vec![hunk(2, 1, 1, 0)], &split), [hunk(2, 1, 1, 1)]);
        assert_eq!(remap(vec![hunk(4, 1, 3, 0)], &split), [hunk(4, 1, 2, 0)]);
        // A clean filter that drops raw line 2.
        assert_eq!(
            remap(vec![hunk(3, 1, 3, 1)], &[hunk(2, 1, 1, 0)]),
            [hunk(3, 1, 4, 1)]
        );
        // A filter that inserts converted line 2: an added line with no raw
        // line is a deletion point after the raw line before it.
        assert_eq!(
            remap(vec![hunk(1, 0, 2, 1)], &[hunk(1, 0, 2, 1)]),
            [hunk(1, 0, 1, 0)]
        );
        assert_eq!(remap(vec![hunk(1, 1, 0, 0)], &split), [hunk(1, 1, 0, 0)]);
    }

    /// Runs of equal lines and changed blocks, from which both the alignment
    /// hunks Git would print and the converted-to-raw oracle follow.
    #[derive(Debug)]
    struct Model {
        alignment: Vec<Hunk>,
        /// The raw lines each converted line holds, indexed from line 1.
        raw_of: Vec<BTreeSet<u32>>,
        /// Unequal blocks: their raw lines, their first converted line
        /// and their converted count.
        unequal: Vec<(BTreeSet<u32>, u32, u32)>,
        raw_lines: u32,
    }

    fn model(
        lead: u32,
        blocks: &[(u32, u32, u32)],
        trail: u32,
    ) -> Model {
        let mut m = Model {
            alignment: Vec::new(),
            raw_of: vec![BTreeSet::new()],
            unequal: Vec::new(),
            raw_lines: 0,
        };
        let mut converted = 0;
        let same = |m: &mut Model, converted: &mut u32, n: u32| {
            for _ in 0..n {
                m.raw_lines += 1;
                *converted += 1;
                m.raw_of.push(BTreeSet::from([m.raw_lines]));
            }
        };
        same(&mut m, &mut converted, lead);
        for (i, &(gap, raw, conv)) in blocks.iter().enumerate() {
            same(&mut m, &mut converted, if i == 0 { gap } else { gap + 1 });
            let (raw_before, conv_before) = (m.raw_lines, converted);
            m.alignment.push(hunk(
                raw_before + u32::from(raw > 0),
                raw,
                conv_before + u32::from(conv > 0),
                conv,
            ));
            let lines: BTreeSet<u32> = (raw_before + 1..=raw_before + raw).collect();
            for k in 0..conv {
                m.raw_of.push(if raw == conv {
                    BTreeSet::from([raw_before + 1 + k])
                } else {
                    lines.clone()
                });
            }
            if raw != conv {
                m.unequal.push((lines, conv_before + 1, conv));
            }
            m.raw_lines += raw;
            converted += conv;
        }
        same(&mut m, &mut converted, trail);
        m
    }

    /// Sorted, separated hunks over `converted` lines: a length of 0 is a
    /// deletion point.
    fn edits(
        picks: &[(u32, u32)],
        converted: u32,
    ) -> Vec<Hunk> {
        let mut hunks = Vec::new();
        let mut next = 0;
        for (i, &(gap, len)) in (0u32..).zip(picks) {
            let start = next + gap + u32::from(len > 0);
            let last = start + len.saturating_sub(1);
            if (len == 0 && start > converted) || (len > 0 && last > converted) {
                break;
            }
            hunks.push(hunk(i + 1, i % 3, start, len));
            next = last + 1;
        }
        hunks
    }

    /// Whether unequal block `block` holds an added line of `edit` or the
    /// deletion point it is.
    fn holds(
        block: &(BTreeSet<u32>, u32, u32),
        edit: &Hunk,
    ) -> bool {
        let &(_, first, count) = block;
        let added = edit.head_start..edit.head_start + edit.head_count;
        if count == 0 {
            // Between converted lines `first - 1` and `first`.
            added.contains(&(first - 1)) && added.contains(&first)
        } else if edit.head_count == 0 {
            let k = edit.head_start;
            first <= k && k + 1 < first + count
        } else {
            (first..first + count).any(|line| added.contains(&line))
        }
    }

    fn blocks() -> impl proptest::strategy::Strategy<Value = Vec<(u32, u32, u32)>> {
        use proptest::strategy::Strategy;
        proptest::collection::vec((0u32..3, 0u32..4, 0u32..4), 0..6)
            .prop_map(|v| v.into_iter().filter(|&(_, r, c)| r + c > 0).collect())
    }

    proptest::proptest! {
        #[test]
        fn remapping_keeps_every_edited_working_tree_line_and_adds_only_lines_that_hold_an_edit(
            lead in 0u32..3,
            blocks in blocks(),
            trail in 0u32..3,
            picks in proptest::collection::vec((0u32..3, 0u32..4), 0..8),
        ) {
            let m = model(lead, &blocks, trail);
            let converted = u32::try_from(m.raw_of.len() - 1).expect("small");
            let hunks = edits(&picks, converted);
            let mapped = remap(hunks.clone(), &m.alignment);
            proptest::prop_assert_eq!(mapped.len(), hunks.len());
            if blocks.iter().all(|&(_, r, c)| r == c) {
                proptest::prop_assert_eq!(&mapped, &hunks);
            }
            for (edit, out) in hunks.iter().zip(&mapped) {
                proptest::prop_assert_eq!(
                    (out.base_start, out.base_count),
                    (edit.base_start, edit.base_count)
                );
                let range = out.head_start..out.head_start + out.head_count;
                proptest::prop_assert!(out.head_start + out.head_count <= m.raw_lines + 1);
                let added = edit.head_start..edit.head_start + edit.head_count;
                for line in added.clone() {
                    for raw in &m.raw_of[line as usize] {
                        proptest::prop_assert!(range.contains(raw), "{raw} of {line} not in {out:?}");
                    }
                }
                for raw in range {
                    let edited = added.clone().any(|line| m.raw_of[line as usize].contains(&raw));
                    let rewritten = m
                        .unequal
                        .iter()
                        .any(|block| block.0.contains(&raw) && holds(block, edit));
                    proptest::prop_assert!(edited || rewritten, "{raw} in {out:?} holds no edit");
                }
            }
        }
    }

    proptest::proptest! {
        #[test]
        fn a_generated_hunk_header_parses_to_its_four_numbers(
            base_start in proptest::num::u32::ANY,
            base_count in proptest::option::of(proptest::num::u32::ANY),
            head_start in proptest::num::u32::ANY,
            head_count in proptest::option::of(proptest::num::u32::ANY),
            heading in proptest::option::of("[ -~]{0,40}"),
        ) {
            let range = |start: u32, count: Option<u32>| match count {
                Some(count) => format!("{start},{count}"),
                None => start.to_string(),
            };
            let heading = heading.map(|h| format!(" {h}")).unwrap_or_default();
            let line = format!(
                "@@ -{} +{} @@{heading}",
                range(base_start, base_count),
                range(head_start, head_count)
            );
            proptest::prop_assert_eq!(
                parse_hunk_header(line.as_bytes()),
                Some(Hunk {
                    base_start,
                    base_count: base_count.unwrap_or(1),
                    head_start,
                    head_count: head_count.unwrap_or(1),
                })
            );
        }
    }
}
