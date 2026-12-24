//! Extract cyclomatic complexity per function, with source spans.
//!
//! We use [`syn`] for two reasons beyond just getting a CC number: it gives
//! us the typed Rust AST with precise line spans for every function, and it
//! handles free functions, impl methods, and nested scopes uniformly via its
//! [`Visit`] trait. LCOV's `FN:line,name` record only gives us the starting
//! line — the span has to come from the AST.

use crate::cache::complexity::{ComplexityCache, FileRecord};
use crate::signals::{self, Signals, Spans};
use anyhow::{Context, Result};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use proc_macro2::{TokenStream, TokenTree};
use rayon::prelude::*;
use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use syn::{
    BinOp, ImplItemFn, ItemFn, ItemImpl, ItemTrait, TraitItemFn,
    ext::IdentExt,
    visit::{self, Visit},
};

/// One function's complexity, with enough location info to join against a
/// coverage report later.
#[derive(Debug, Clone, Serialize)]
pub struct FunctionComplexity {
    /// Path to the source file, exactly as produced by the walk: absolute
    /// when the analysis root was absolute, relative otherwise (e.g. under
    /// the CLI default `--path .`). Never canonicalized here — path
    /// resolution against coverage data is `merge`'s job.
    pub file: PathBuf,
    /// Function name. Closures are not extracted as separate entries.
    pub name: String,
    /// 1-indexed first line of the function (inclusive).
    pub start_line: usize,
    /// 1-indexed last line of the function (inclusive).
    pub end_line: usize,
    /// `McCabe` cyclomatic complexity, minimum 1.0. Each `?` contributes the
    /// analysis's try weight rather than a fixed 1, so the value is
    /// fractional whenever that weight is.
    pub cyclomatic: f64,
    /// Structural maintainability signals (spec 43). Always computed;
    /// whether they are reported is the caller's decision.
    pub signals: Signals,
    /// Where each signal comes from (spec 43): the line ranges a reason
    /// points at.
    pub spans: Spans,
}

/// Analyze a single Rust source file and return every function found.
///
/// Top-level module scope (the file itself) is intentionally excluded —
/// CRAP is a per-function metric, and rolling up file-level CC into the
/// formula produces misleading scores on large files.
pub fn analyze_file(path: &Path) -> Result<Vec<FunctionComplexity>> {
    analyze_file_weighted(path, crate::config::DEFAULT_TRY_WEIGHT)
}

/// [`analyze_file`], with each `?` operator counting `try_weight` instead
/// of 1. Every other decision point keeps its fixed cost of 1.
///
/// `try_weight` is expected to be finite and non-negative; validating it is
/// the caller's job.
pub fn analyze_file_weighted(
    path: &Path,
    try_weight: f64,
) -> Result<Vec<FunctionComplexity>> {
    let source = std::fs::read_to_string(path)
        .with_context(|| format!("reading source file {}", path.display()))?;
    analyze_source(path, &source, try_weight)
}

/// [`analyze_file_weighted`] on `source`, already read from `path`.
///
/// # Errors
///
/// When `source` is not valid Rust.
pub fn analyze_source(
    path: &Path,
    source: &str,
    try_weight: f64,
) -> Result<Vec<FunctionComplexity>> {
    analyze_source_with(path, source, try_weight, TestCode::Skip)
}

/// [`analyze_source`], leaving test code out or in as `test_code` says.
///
/// # Errors
///
/// When `source` is not valid Rust.
pub fn analyze_source_with(
    path: &Path,
    source: &str,
    try_weight: f64,
    test_code: TestCode,
) -> Result<Vec<FunctionComplexity>> {
    let syntax = syn::parse_file(source).with_context(|| format!("parsing {}", path.display()))?;
    let mut visitor = FunctionVisitor {
        test_code,
        file: path,
        out: Vec::new(),
        impl_type: None,
        try_weight,
    };
    visitor.visit_file(&syntax);
    Ok(visitor.out)
}

/// Whether the code that only tests compile is analyzed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TestCode {
    /// Leave it out: the default.
    #[default]
    Skip,
    /// Treat it like any other source.
    Include,
}

impl TestCode {
    pub(crate) fn skips_function(
        self,
        attrs: &[syn::Attribute],
    ) -> bool {
        self == Self::Skip && is_test_code(attrs)
    }

    /// Whether to skip a file or module with these attributes.
    pub(crate) fn skips_module(
        self,
        attrs: &[syn::Attribute],
    ) -> bool {
        self == Self::Skip && is_cfg_test(attrs)
    }

    /// Whether to skip `item` as gated as a whole.
    pub(crate) fn skips_block(
        self,
        item: &syn::Item,
    ) -> bool {
        self == Self::Skip && is_test_block(item)
    }

    fn skipped_files(
        self,
        files: &[PathBuf],
    ) -> HashSet<PathBuf> {
        match self {
            Self::Skip => crate::test_files::test_only(files),
            Self::Include => HashSet::new(),
        }
    }
}

/// Returns `true` for a function that only tests compile: `#[test]`, a test
/// attribute of a runtime such as `#[tokio::test]`, or a gate on `test`.
pub(crate) fn is_test_code(attrs: &[syn::Attribute]) -> bool {
    is_cfg_test(attrs)
        || attrs
            .iter()
            .any(|a| a.path().segments.last().is_some_and(|s| s.ident == "test"))
}

/// Returns `true` for an `impl`, trait, constant or static gated on `test`
/// as a whole. The last two can hold functions in their value. The
/// visitors of the other items look at their own attributes.
pub(crate) fn is_test_block(item: &syn::Item) -> bool {
    match item {
        syn::Item::Impl(block) => is_cfg_test(&block.attrs),
        syn::Item::Trait(block) => is_cfg_test(&block.attrs),
        syn::Item::Const(value) => is_cfg_test(&value.attrs),
        syn::Item::Static(value) => is_cfg_test(&value.attrs),
        _ => false,
    }
}

/// Returns `true` if `attrs` holds a `#[cfg]` whose predicate requires `test`.
///
/// That is `#[cfg(test)]`, or an `all(...)` with such a term, as in
/// `#[cfg(all(test, feature = "integration"))]`: either compiles only under
/// `cargo test`. `not(test)` and `any(test, ...)` can compile outside tests, so
/// they are left alone.
pub(crate) fn is_cfg_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| match &a.meta {
        syn::Meta::List(list) if is_named(&list.path, "cfg") => {
            matches!(terms(list.tokens.clone()).as_slice(), [only] if requires_test(only))
        },
        _ => false,
    })
}

/// Each term is parsed on its own, so a term syn cannot read as a `Meta`,
/// such as `true`, never hides a `test` beside it. Such a term is not `test`.
fn requires_test(term: &TokenStream) -> bool {
    match syn::parse2::<syn::Meta>(term.clone()) {
        Ok(syn::Meta::Path(path)) => is_named(&path, "test"),
        Ok(syn::Meta::List(list)) if is_named(&list.path, "all") => {
            terms(list.tokens).iter().any(requires_test)
        },
        _ => false,
    }
}

/// The comma-separated terms of a predicate list, without a trailing empty one.
fn terms(tokens: TokenStream) -> Vec<TokenStream> {
    let mut terms = Vec::new();
    let mut current = TokenStream::new();
    for tree in tokens {
        if matches!(&tree, TokenTree::Punct(p) if p.as_char() == ',') {
            terms.push(std::mem::take(&mut current));
        } else {
            current.extend([tree]);
        }
    }
    if !current.is_empty() {
        terms.push(current);
    }
    terms
}

/// `rustc` reads `r#test` as `test`.
fn is_named(
    path: &syn::Path,
    name: &str,
) -> bool {
    path.get_ident().is_some_and(|id| id.unraw() == name)
}

/// Extract a simple type name from an `impl` self-type for use as a prefix.
///
/// `impl Foo` and `impl Trait for Foo` both yield `Some("Foo")`.
/// Exotic cases like `impl dyn Trait` yield `None`.
fn impl_type_name(ty: &syn::Type) -> Option<String> {
    if let syn::Type::Path(tp) = ty {
        tp.path.segments.last().map(|s| s.ident.to_string())
    } else {
        None
    }
}

/// syn visitor that collects one [`FunctionComplexity`] per function item.
struct FunctionVisitor<'a> {
    file: &'a Path,
    out: Vec<FunctionComplexity>,
    /// Type name of the enclosing `impl` block, or name of the enclosing
    /// trait, if any.
    impl_type: Option<String>,
    /// What each `?` operator adds to a function's CC.
    try_weight: f64,
    test_code: TestCode,
}

impl<'ast> Visit<'ast> for FunctionVisitor<'_> {
    fn visit_item(
        &mut self,
        node: &'ast syn::Item,
    ) {
        if !self.test_code.skips_block(node) {
            visit::visit_item(self, node);
        }
    }

    fn visit_item_fn(
        &mut self,
        node: &'ast ItemFn,
    ) {
        // Skip test functions — they are never in LCOV output and would
        // always score as 0% covered, producing misleading CRAP scores.
        if self.test_code.skips_function(&node.attrs) {
            return;
        }
        let name = node.sig.ident.to_string();
        let start_line = node.sig.fn_token.span.start().line;
        let end_line = node.block.brace_token.span.close().end().line;
        let cyclomatic = count_cyclomatic(&node.block, self.try_weight);
        let measured = signals::compute(&node.block, start_line, end_line);
        self.out.push(FunctionComplexity {
            file: self.file.to_path_buf(),
            name,
            start_line,
            end_line,
            cyclomatic,
            signals: measured.signals,
            spans: measured.spans,
        });
        // Do NOT recurse: skip nested fn items inside function bodies.
    }

    fn visit_item_impl(
        &mut self,
        node: &'ast ItemImpl,
    ) {
        // Set the self-type for the duration of this impl block so that
        // visit_impl_item_fn can prefix method names with it.
        let prev = self.impl_type.take();
        self.impl_type = impl_type_name(&node.self_ty);
        visit::visit_item_impl(self, node);
        self.impl_type = prev;
    }

    fn visit_impl_item_fn(
        &mut self,
        node: &'ast ImplItemFn,
    ) {
        self.push_method(&node.attrs, &node.sig, &node.block);
    }

    fn visit_item_trait(
        &mut self,
        node: &'ast ItemTrait,
    ) {
        // A default method is named after its trait, as an impl method is
        // after its self type.
        let prev = self.impl_type.replace(node.ident.to_string());
        visit::visit_item_trait(self, node);
        self.impl_type = prev;
    }

    fn visit_trait_item_fn(
        &mut self,
        node: &'ast TraitItemFn,
    ) {
        // A required method has no body, so nothing to score.
        if let Some(block) = &node.default {
            self.push_method(&node.attrs, &node.sig, block);
        }
    }

    fn visit_file(
        &mut self,
        node: &'ast syn::File,
    ) {
        if !self.test_code.skips_module(&node.attrs) {
            visit::visit_file(self, node);
        }
    }

    fn visit_item_mod(
        &mut self,
        node: &'ast syn::ItemMod,
    ) {
        // Skip the entire module gated on `test`: functions inside it never
        // appear in coverage reports and would all score pessimistically.
        if !self.test_code.skips_module(&node.attrs) {
            visit::visit_item_mod(self, node);
        }
    }
}

impl FunctionVisitor<'_> {
    /// Record a method with a body, prefixed with the enclosing impl's self
    /// type or trait's name. `#[test]` methods are skipped.
    fn push_method(
        &mut self,
        attrs: &[syn::Attribute],
        sig: &syn::Signature,
        block: &syn::Block,
    ) {
        if self.test_code.skips_function(attrs) {
            return;
        }
        let method = sig.ident.to_string();
        let name = match &self.impl_type {
            Some(ty) => format!("{ty}::{method}"),
            None => method,
        };
        let start_line = sig.fn_token.span.start().line;
        let end_line = block.brace_token.span.close().end().line;
        let measured = signals::compute(block, start_line, end_line);
        self.out.push(FunctionComplexity {
            file: self.file.to_path_buf(),
            name,
            start_line,
            end_line,
            cyclomatic: count_cyclomatic(block, self.try_weight),
            signals: measured.signals,
            spans: measured.spans,
        });
    }
}

/// Compute cyclomatic complexity for a function body.
///
/// Base count is 1 (the single straight-line path). Each decision point adds
/// 1, except `?`, which adds `try_weight`. The weight scales increments only,
/// never the base. It is applied once, as a product over the `?` count, so a
/// non-dyadic weight such as 0.1 does not accumulate float drift the way a
/// per-occurrence sum would.
fn count_cyclomatic(
    body: &syn::Block,
    try_weight: f64,
) -> f64 {
    let mut counter = CcCounter::default();
    counter.visit_block(body);
    f64::from(1 + counter.decisions) + try_weight * f64::from(counter.tries)
}

/// Visitor that counts decision points to compute cyclomatic complexity.
#[derive(Default)]
struct CcCounter {
    decisions: u32,
    tries: u32,
}

impl<'ast> Visit<'ast> for CcCounter {
    fn visit_expr_if(
        &mut self,
        node: &'ast syn::ExprIf,
    ) {
        self.decisions += 1;
        visit::visit_expr_if(self, node); // recurse to catch else-if chains
    }

    fn visit_expr_for_loop(
        &mut self,
        node: &'ast syn::ExprForLoop,
    ) {
        self.decisions += 1;
        visit::visit_expr_for_loop(self, node);
    }

    fn visit_expr_while(
        &mut self,
        node: &'ast syn::ExprWhile,
    ) {
        self.decisions += 1;
        visit::visit_expr_while(self, node);
    }

    fn visit_expr_loop(
        &mut self,
        node: &'ast syn::ExprLoop,
    ) {
        self.decisions += 1;
        visit::visit_expr_loop(self, node);
    }

    fn visit_arm(
        &mut self,
        node: &'ast syn::Arm,
    ) {
        self.decisions += 1;
        visit::visit_arm(self, node);
    }

    fn visit_expr_binary(
        &mut self,
        node: &'ast syn::ExprBinary,
    ) {
        if matches!(node.op, BinOp::And(_) | BinOp::Or(_)) {
            self.decisions += 1;
        }
        visit::visit_expr_binary(self, node);
    }

    fn visit_expr_try(
        &mut self,
        node: &'ast syn::ExprTry,
    ) {
        self.tries += 1;
        visit::visit_expr_try(self, node);
    }

    fn visit_expr_closure(
        &mut self,
        _node: &'ast syn::ExprClosure,
    ) {
        // Do not recurse into closures: their decision points belong to their
        // own logical scope, not to the enclosing function's CC.
    }

    fn visit_item(
        &mut self,
        _node: &'ast syn::Item,
    ) {
        // Do not recurse into items nested in the function body (a local
        // `fn`, `impl`, `mod`, `trait`, `const`, …): like closures, they are
        // their own logical scope. Without this stop, syn's default visitor
        // walks `Stmt::Item` and a helper fn defined inside the body would
        // silently inflate the enclosing function's CC while never being
        // reported itself.
    }
}

/// Build a `GlobSet` from a slice of glob pattern strings.
fn build_exclude_set<S: AsRef<str>>(patterns: &[S]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pat in patterns {
        let glob = GlobBuilder::new(pat.as_ref())
            .literal_separator(true) // `*` stays within one component; `**` crosses
            .build()
            .with_context(|| format!("invalid exclude pattern: {:?}", pat.as_ref()))?;
        builder.add(glob);
    }
    builder.build().context("building exclude glob set")
}

/// The exclude globs of a walk, matched on up to two bases (spec 40).
///
/// Member-only globs (the defaults and the nested-member excludes) match the
/// path below the walked root and nothing else: spec 14 needs `tests/**` to
/// mean each crate's own `tests/`. User globs match that path and, when there
/// is a workspace root, the path below the workspace root too.
#[derive(Debug, Default)]
pub struct ExcludeMatcher {
    member_only: GlobSet,
    user: GlobSet,
    workspace_root: Option<PathBuf>,
    /// One flag per user glob: whether any [`check`](Self::check) matched it.
    matched: Vec<AtomicBool>,
    test_code: TestCode,
}

/// What [`ExcludeMatcher::check`] decided for one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exclusion {
    /// True when any glob, member-only or user, matched.
    pub excluded: bool,
    /// The index of every user glob that matched under either base,
    /// ascending and without repeats, whether or not another glob matched
    /// too.
    pub user_globs: Vec<usize>,
}

impl ExcludeMatcher {
    /// # Errors
    ///
    /// Returns an error when a pattern is not a valid glob.
    pub fn new<M: AsRef<str>, U: AsRef<str>>(
        member_only: &[M],
        user: &[U],
        workspace_root: Option<&Path>,
    ) -> Result<Self> {
        Ok(Self {
            member_only: build_exclude_set(member_only)?,
            user: build_exclude_set(user)?,
            workspace_root: workspace_root.map(Path::to_path_buf),
            matched: user.iter().map(|_| AtomicBool::new(false)).collect(),
            test_code: TestCode::Skip,
        })
    }

    /// The same globs, with test code left out of the walk or in it.
    #[must_use]
    pub fn with_test_code(
        self,
        test_code: TestCode,
    ) -> Self {
        Self { test_code, ..self }
    }

    pub(crate) fn test_code(&self) -> TestCode {
        self.test_code
    }

    /// Every glob member-only and no workspace root: the single-base
    /// matching every `&[S]` entry point has always done.
    ///
    /// # Errors
    ///
    /// Returns an error when a pattern is not a valid glob.
    pub fn member_only<S: AsRef<str>>(excludes: &[S]) -> Result<Self> {
        Self::new(excludes, &[] as &[&str], None)
    }

    /// Match `file`, found by walking `root`, and remember every user glob
    /// that matched for [`user_globs_matched`](Self::user_globs_matched).
    /// Capture the walk's match counts before reusing this matcher in a later pass.
    /// Subsequent checks also contribute to its cumulative counts.
    #[must_use]
    pub fn check(
        &self,
        root: &Path,
        file: &Path,
    ) -> Exclusion {
        let below_root = file.strip_prefix(root).ok();
        let below_workspace = self
            .workspace_root
            .as_deref()
            .and_then(|workspace| file.strip_prefix(workspace).ok());
        let mut user_globs: Vec<usize> = below_root
            .into_iter()
            .chain(below_workspace)
            .flat_map(|rel| self.user.matches(rel))
            .collect();
        user_globs.sort_unstable();
        user_globs.dedup();
        for &i in &user_globs {
            self.matched[i].store(true, Ordering::Relaxed);
        }
        let excluded =
            !user_globs.is_empty() || below_root.is_some_and(|rel| self.member_only.is_match(rel));
        Exclusion {
            excluded,
            user_globs,
        }
    }

    /// For each user glob, in order: whether any file checked so far matched
    /// it under either base.
    #[must_use]
    pub fn user_globs_matched(&self) -> Vec<bool> {
        self.matched
            .iter()
            .map(|flag| flag.load(Ordering::Relaxed))
            .collect()
    }
}

/// Walk a directory tree and analyze every `.rs` file, honoring `.gitignore`.
///
/// `excludes` is a list of glob patterns (relative to `root`) for paths that
/// should be skipped. Use `**` to cross directory boundaries:
/// `"tests/**"` excludes all files under `tests/`.
///
/// Files that fail to parse are logged to stderr but do not abort the whole
/// run — one corrupt file in a 10k-file workspace shouldn't break CI.
pub fn analyze_tree<S: AsRef<str>>(
    root: &Path,
    excludes: &[S],
) -> Result<Vec<FunctionComplexity>> {
    analyze_tree_weighted(root, excludes, crate::config::DEFAULT_TRY_WEIGHT)
}

/// [`analyze_tree`], with each `?` operator counting `try_weight` instead of
/// 1. See [`analyze_file_weighted`].
pub fn analyze_tree_weighted<S: AsRef<str>>(
    root: &Path,
    excludes: &[S],
    try_weight: f64,
) -> Result<Vec<FunctionComplexity>> {
    let excludes = ExcludeMatcher::member_only(excludes)?;
    Ok(analyze_tree_matching(root, &excludes, try_weight))
}

/// [`analyze_tree_weighted`], with the files to skip decided by `excludes`.
#[must_use]
pub fn analyze_tree_matching(
    root: &Path,
    excludes: &ExcludeMatcher,
    try_weight: f64,
) -> Vec<FunctionComplexity> {
    walk_tree(root, excludes, try_weight, None).functions
}

/// What [`walk_tree`] found, with the files it covered.
#[derive(Debug, Default)]
pub struct TreeWalk {
    /// Every function, in walk order.
    pub functions: Vec<FunctionComplexity>,
    /// One record per file analysed to store in the next cache: see
    /// [`CachedAnalysis::records`]. Empty without a cache.
    pub records: Vec<FileRecord>,
    /// Every file walked, spelled as in [`FunctionComplexity::file`],
    /// whether or not it holds a function.
    pub files: Vec<PathBuf>,
    /// The files among them that could not be read or parsed. Each was
    /// reported on stderr.
    pub failed: Vec<PathBuf>,
}

/// Analyze every `.rs` file under `root` that `excludes` leaves in, serving
/// unchanged files from `cache` when there is one. A cache computes under
/// its own `?` weight, which is expected to equal `try_weight`. Its entries
/// hold no test code, so a walk that includes test code does not use it.
#[must_use]
pub fn walk_tree(
    root: &Path,
    excludes: &ExcludeMatcher,
    try_weight: f64,
    cache: Option<&ComplexityCache>,
) -> TreeWalk {
    let cache = cache.filter(|_| excludes.test_code == TestCode::Skip);
    let files = rust_files_matching(root, excludes);
    let canonical_root = cache.and_then(|_| std::fs::canonicalize(root).ok());
    // Each file is independent, so rayon can schedule them across all
    // available cores with no synchronization.
    let analysed: Vec<Option<AnalysedFile>> = files
        .par_iter()
        .map(|path| {
            let entry = cache.zip(cache_key(path, root, canonical_root.as_deref()));
            analyze_walked_file(path, try_weight, entry, excludes.test_code)
        })
        .collect();
    let mut walk = TreeWalk::default();
    for (path, analysed) in files.iter().zip(analysed) {
        match analysed {
            Some((functions, record)) => {
                walk.functions.extend(functions);
                walk.records.extend(record);
            },
            None => walk.failed.push(path.clone()),
        }
    }
    walk.files = files;
    walk
}

/// What [`analyze_tree_cached`] found: the functions, in walk order, and one
/// record per file analysed to store in the next cache.
#[derive(Debug)]
pub struct CachedAnalysis {
    /// Every function, exactly as [`analyze_tree_weighted`] would return it.
    pub functions: Vec<FunctionComplexity>,
    /// One record per file that was served or parsed; files that could not
    /// be read or parsed have none.
    pub records: Vec<FileRecord>,
}

/// [`analyze_tree_weighted`], serving each file from `cache` when its
/// content is unchanged and parsing it otherwise (spec 10). The `?` weight
/// is the cache's own, so a cache can never mix two weights.
///
/// The functions and the warnings are the same as an uncached walk's. Each
/// file is keyed by the canonical walk root joined with its path below the
/// root, so the key does not depend on how the root was spelled.
#[must_use]
pub fn analyze_tree_cached(
    root: &Path,
    excludes: &ExcludeMatcher,
    cache: &ComplexityCache,
) -> CachedAnalysis {
    let TreeWalk {
        functions, records, ..
    } = walk_tree(root, excludes, cache.try_weight(), Some(cache));
    CachedAnalysis { functions, records }
}

/// The canonical path `path` is cached under: the canonical root joined
/// with its path below `root` (the root itself when `--path` named the
/// file). `None` when the root could not be canonicalized: that file is
/// parsed and not stored.
fn cache_key(
    path: &Path,
    root: &Path,
    canonical_root: Option<&Path>,
) -> Option<PathBuf> {
    let below = path.strip_prefix(root).ok()?;
    let canonical = canonical_root?;
    Some(if below.as_os_str().is_empty() {
        canonical.to_path_buf()
    } else {
        canonical.join(below)
    })
}

/// One file's functions, and its record when it was looked up in a cache.
type AnalysedFile = (Vec<FunctionComplexity>, Option<FileRecord>);

/// One file of [`walk_tree`], looked up in the cache under its key when it
/// has both. `None` when the file could not be read or parsed, after a
/// warning on stderr.
fn analyze_walked_file(
    path: &Path,
    try_weight: f64,
    entry: Option<(&ComplexityCache, PathBuf)>,
    test_code: TestCode,
) -> Option<AnalysedFile> {
    analyze_bytes(path, try_weight, entry, test_code)
        .inspect_err(|err| eprintln!("warning: could not analyze {}: {err}", path.display()))
        .ok()
}

fn analyze_bytes(
    path: &Path,
    try_weight: f64,
    entry: Option<(&ComplexityCache, PathBuf)>,
    test_code: TestCode,
) -> Result<AnalysedFile> {
    let context = || format!("reading source file {}", path.display());
    let bytes = std::fs::read(path).with_context(context)?;
    if let Some((cache, key)) = &entry
        && let Some(hit) = cache.lookup(key, &bytes, path)
    {
        return Ok((hit.functions, Some(hit.record)));
    }
    let source = std::str::from_utf8(&bytes).with_context(context)?;
    let functions = analyze_source_with(path, source, try_weight, test_code)?;
    let record = entry.map(|(_, key)| FileRecord::new(key, &bytes, &functions));
    Ok((functions, record))
}

/// Every `.rs` file under `root` that survives `excludes` and `.gitignore`,
/// and that not only tests compile unless `excludes` takes test code in.
///
/// Shared by the complexity pass and the duplicate pass so the two can never
/// disagree about which files are in scope.
///
/// # Errors
///
/// Returns an error when an exclude pattern is not a valid glob.
pub fn rust_files<S: AsRef<str>>(
    root: &Path,
    excludes: &[S],
) -> Result<Vec<PathBuf>> {
    let excludes = ExcludeMatcher::member_only(excludes)?;
    Ok(rust_files_matching(root, &excludes))
}

/// [`rust_files`], with the files to skip decided by `excludes`.
#[must_use]
pub fn rust_files_matching(
    root: &Path,
    excludes: &ExcludeMatcher,
) -> Vec<PathBuf> {
    // Single-threaded walk — the filesystem is inherently sequential and the
    // ignore crate is not Send.
    let files: Vec<PathBuf> = ignore::WalkBuilder::new(root)
        .standard_filters(true)
        .build()
        .filter_map(|result| {
            let entry = match result {
                Ok(e) => e,
                Err(err) => {
                    eprintln!("warning: walk error: {err}");
                    return None;
                },
            };
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                return None;
            }
            if entry.path().extension().and_then(|e| e.to_str()) != Some("rs") {
                return None;
            }
            Some(entry.path().to_path_buf())
        })
        .collect();
    // An excluded file can still declare modules, so this comes first.
    let tests = excludes.test_code.skipped_files(&files);
    files
        .into_iter()
        .filter(|file| !excludes.check(root, file).excluded && !tests.contains(file))
        .collect()
}

#[cfg(test)]
#[expect(
    clippy::float_cmp,
    reason = "CC is a whole decision count plus one `weight × tries` product; the tests recompute that same expression or compare against values it yields exactly, so exact equality is the right comparison"
)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::io::Write;

    fn write_temp(source: &str) -> tempfile::NamedTempFile {
        let mut f = tempfile::Builder::new()
            .suffix(".rs")
            .tempfile()
            .expect("tempfile");
        f.write_all(source.as_bytes()).expect("write");
        f
    }

    #[test]
    fn trivial_function_has_cc_one() {
        let f = write_temp("fn hello() -> i32 { 42 }");
        let fns = analyze_file(f.path()).expect("analyze");
        assert_eq!(fns.len(), 1);
        assert_eq!(fns[0].name, "hello");
        assert_eq!(fns[0].cyclomatic, 1.0);
    }

    #[test]
    fn branching_increases_cc() {
        let f = write_temp(
            r#"
fn check(x: i32) -> &'static str {
    if x < 0 {
        "neg"
    } else if x == 0 {
        "zero"
    } else {
        "pos"
    }
}
"#,
        );
        let fns = analyze_file(f.path()).expect("analyze");
        assert_eq!(fns.len(), 1);
        assert!(
            fns[0].cyclomatic >= 3.0,
            "expected CC ≥ 3 for two-branch if/else, got {}",
            fns[0].cyclomatic
        );
    }

    #[test]
    fn nested_fn_does_not_inflate_enclosing_cc() {
        // A local helper fn is its own scope, exactly like a closure: its
        // decision points must not leak into the outer function's count.
        let f = write_temp(
            r"
fn outer() -> i32 {
    fn inner(y: i32) -> i32 {
        if y > 0 { y } else { -y }
    }
    inner(1)
}
",
        );
        let fns = analyze_file(f.path()).expect("analyze");
        assert_eq!(fns.len(), 1, "nested fns are not extracted as entries");
        assert_eq!(fns[0].name, "outer");
        assert_eq!(
            fns[0].cyclomatic, 1.0,
            "inner's `if` must not count toward outer"
        );
    }

    #[test]
    fn nested_impl_and_mod_do_not_inflate_enclosing_cc() {
        let f = write_temp(
            r"
fn outer() -> u32 {
    struct S;
    impl S {
        fn branchy(x: u32) -> u32 {
            match x {
                0 => 1,
                1 => 2,
                _ => 3,
            }
        }
    }
    mod local {
        pub fn helper(b: bool) -> bool {
            b && !b || b
        }
    }
    S::branchy(local::helper(true) as u32)
}
",
        );
        let fns = analyze_file(f.path()).expect("analyze");
        assert_eq!(fns.len(), 1);
        assert_eq!(
            fns[0].cyclomatic, 1.0,
            "match arms and boolean operators inside nested impl/mod items \
             must not count toward outer"
        );
    }

    #[test]
    fn code_after_a_nested_item_still_counts() {
        // The item stop must not swallow the rest of the enclosing body:
        // decision points after the nested fn still belong to outer.
        let f = write_temp(
            r"
fn outer(x: i32) -> i32 {
    fn inner() -> i32 { 1 }
    if x > 0 { inner() } else { 0 }
}
",
        );
        let fns = analyze_file(f.path()).expect("analyze");
        assert_eq!(fns.len(), 1);
        assert_eq!(
            fns[0].cyclomatic, 2.0,
            "outer's own `if` after the nested item must still count"
        );
    }

    #[test]
    fn multiple_functions_are_all_found() {
        let f = write_temp(
            r"
fn a() {}
fn b() {}
fn c() {}
",
        );
        let fns = analyze_file(f.path()).expect("analyze");
        let names: Vec<_> = fns.iter().map(|fc| fc.name.as_str()).collect();
        assert!(names.contains(&"a"));
        assert!(names.contains(&"b"));
        assert!(names.contains(&"c"));
    }

    #[test]
    fn for_loop_adds_one_to_cc() {
        // Kills: visit_expr_for_loop replaced with (), += with -=, += with *=
        let f = write_temp("fn foo(n: i32) -> i32 { let mut s = 0; for _i in 0..n { s += 1; } s }");
        let fns = analyze_file(f.path()).expect("analyze");
        assert_eq!(
            fns[0].cyclomatic, 2.0,
            "for loop must add exactly 1 to base CC"
        );
    }

    #[test]
    fn while_loop_adds_one_to_cc() {
        // Kills: visit_expr_while replaced with (), += with -=, += with *=
        let f = write_temp("fn foo(mut n: i32) -> i32 { while n > 0 { n -= 1; } n }");
        let fns = analyze_file(f.path()).expect("analyze");
        assert_eq!(
            fns[0].cyclomatic, 2.0,
            "while loop must add exactly 1 to base CC"
        );
    }

    #[test]
    fn loop_expr_adds_one_to_cc() {
        // Kills: visit_expr_loop replaced with (), += with -=, += with *=
        let f = write_temp("fn foo() { loop { break; } }");
        let fns = analyze_file(f.path()).expect("analyze");
        assert_eq!(fns[0].cyclomatic, 2.0, "loop must add exactly 1 to base CC");
    }

    #[test]
    fn match_arms_each_add_one_to_cc() {
        // Kills: visit_arm replaced with (), += with -=, += with *=
        let f = write_temp("fn foo(x: u8) -> u8 { match x { 0 => 1, 1 => 2, _ => 3 } }");
        let fns = analyze_file(f.path()).expect("analyze");
        assert_eq!(fns[0].cyclomatic, 4.0, "3-arm match must add 3 to base CC");
    }

    #[test]
    fn logical_and_adds_one_to_cc() {
        // Kills: visit_expr_binary replaced with (), += with -=, += with *=
        let f = write_temp("fn foo(a: bool, b: bool) -> bool { a && b }");
        let fns = analyze_file(f.path()).expect("analyze");
        assert_eq!(fns[0].cyclomatic, 2.0, "&& must add exactly 1 to base CC");
    }

    #[test]
    fn logical_or_adds_one_to_cc() {
        // Kills: visit_expr_binary for || case
        let f = write_temp("fn foo(a: bool, b: bool) -> bool { a || b }");
        let fns = analyze_file(f.path()).expect("analyze");
        assert_eq!(fns[0].cyclomatic, 2.0, "|| must add exactly 1 to base CC");
    }

    #[test]
    fn bitwise_ops_do_not_increase_cc() {
        // & and | are not control flow — they must NOT add to CC.
        let f = write_temp("fn foo(a: u8, b: u8) -> u8 { a & b | a }");
        let fns = analyze_file(f.path()).expect("analyze");
        assert_eq!(fns[0].cyclomatic, 1.0, "bitwise ops must not affect CC");
    }

    #[test]
    fn try_operator_adds_one_to_cc() {
        // Kills: visit_expr_try replaced with (), += with -=, += with *=
        let f = write_temp("fn foo() -> Option<i32> { let x: Option<i32> = Some(1); Some(x?) }");
        let fns = analyze_file(f.path()).expect("analyze");
        assert_eq!(
            fns[0].cyclomatic, 2.0,
            "? operator must add exactly 1 to base CC"
        );
    }

    /// A function whose only decision points are two `?` operators.
    const TWO_TRIES: &str = "fn run() -> R { f1()?; f2()?; Ok(()) }";

    #[test]
    fn default_weight_preserves_mccabe_exactly() {
        let f = write_temp(TWO_TRIES);
        let unweighted = analyze_file(f.path()).expect("analyze");
        assert_eq!(unweighted[0].cyclomatic, 3.0, "two `?` add 2 to base CC");
        let weighted = analyze_file_weighted(f.path(), 1.0).expect("analyze");
        assert_eq!(
            weighted[0].cyclomatic, 3.0,
            "weight 1.0 must match the unweighted count"
        );
    }

    #[test]
    fn zero_weight_makes_error_propagation_free() {
        let f = write_temp(TWO_TRIES);
        let fns = analyze_file_weighted(f.path(), 0.0).expect("analyze");
        assert_eq!(fns[0].cyclomatic, 1.0, "`?` must cost nothing at weight 0");
        assert_eq!(
            crate::score::crap(fns[0].cyclomatic, 0.0),
            2.0,
            "CC 1 at 0% coverage scores 1² × 1 + 1"
        );
    }

    #[test]
    fn fractional_weight_accumulates_per_occurrence() {
        let f = write_temp("fn run() -> R { f()?; Ok(()) }");
        let fns = analyze_file_weighted(f.path(), 0.5).expect("analyze");
        assert_eq!(fns[0].cyclomatic, 1.5, "one `?` at weight 0.5 adds 0.5");
    }

    #[test]
    fn non_dyadic_weights_do_not_drift_across_occurrences() {
        let tries = |n: usize| {
            write_temp(&format!(
                "fn run() -> R {{ {} Ok(()) }}",
                "f()?; ".repeat(n)
            ))
        };
        let cc = |n: usize, w: f64| {
            analyze_file_weighted(tries(n).path(), w).expect("analyze")[0].cyclomatic
        };
        // Summed per occurrence these land at 1.9999999999999998,
        // 2.000000000000001 and 3.999999999999999.
        assert_eq!(cc(5, 0.2), 2.0, "five `?` at 0.2");
        assert_eq!(cc(10, 0.1), 2.0, "ten `?` at 0.1");
        assert_eq!(cc(10, 0.3), 4.0, "ten `?` at 0.3");
    }

    #[test]
    fn other_decision_points_keep_their_fixed_cost() {
        let f = write_temp("fn run(a: bool, b: bool) -> R { if a && b { f()?; } Ok(()) }");
        let fns = analyze_file_weighted(f.path(), 0.0).expect("analyze");
        assert_eq!(
            fns[0].cyclomatic, 3.0,
            "`if` and `&&` keep +1 each; only the `?` is discounted"
        );
    }

    #[test]
    fn try_weight_applies_to_impl_methods() {
        let f = write_temp("struct S; impl S { fn run(&self) -> R { f()?; Ok(()) } }");
        let fns = analyze_file_weighted(f.path(), 0.25).expect("analyze");
        assert_eq!(fns[0].name, "S::run");
        assert_eq!(
            fns[0].cyclomatic, 1.25,
            "methods are weighted like free fns"
        );
    }

    #[test]
    fn analyze_tree_weighted_applies_the_weight_to_every_file() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("a.rs"), "fn a() -> R { f()?; Ok(()) }").expect("write a.rs");
        fs::write(dir.path().join("b.rs"), TWO_TRIES).expect("write b.rs");

        let mut fns = analyze_tree_weighted(dir.path(), &[] as &[&str], 0.5).expect("analyze");
        fns.sort_by(|x, y| x.name.cmp(&y.name));
        let ccs: Vec<(&str, f64)> = fns
            .iter()
            .map(|f| (f.name.as_str(), f.cyclomatic))
            .collect();
        assert_eq!(ccs, [("a", 1.5), ("run", 2.0)]);
    }

    #[test]
    fn analyze_tree_counts_try_at_full_weight() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("lib.rs"), TWO_TRIES).expect("write");

        let fns = analyze_tree(dir.path(), &[] as &[&str]).expect("analyze");
        assert_eq!(fns[0].cyclomatic, 3.0, "the unweighted walk is weight 1.0");
    }

    #[test]
    fn closure_decisions_not_counted_in_enclosing_fn() {
        // A closure with branches must not inflate the outer function's CC.
        let f = write_temp("fn foo() -> i32 { let f = |x: i32| if x > 0 { x } else { -x }; f(1) }");
        let fns = analyze_file(f.path()).expect("analyze");
        assert_eq!(
            fns[0].cyclomatic, 1.0,
            "closure branches must not leak into outer CC"
        );
    }

    #[test]
    fn trait_default_methods_are_scored_and_required_ones_are_not() {
        let f = write_temp(
            r"
trait Shape {
    fn area(&self) -> f64;
    fn label(&self, x: i32) -> i32 {
        if x > 0 { 1 } else if x < 0 { 2 } else { 3 }
    }
}
",
        );
        let fns = analyze_file(f.path()).expect("analyze");
        let names: Vec<_> = fns.iter().map(|fc| fc.name.as_str()).collect();
        assert_eq!(names, ["Shape::label"], "got {names:?}");
        let label = &fns[0];
        assert!((label.cyclomatic - 3.0).abs() < f64::EPSILON);
        assert_eq!((label.start_line, label.end_line), (4, 6));
    }

    #[test]
    fn impl_methods_are_found() {
        let f = write_temp(
            r"
struct Foo;
impl Foo {
    fn bar(&self) -> i32 { 1 }
    fn baz(&self, x: i32) -> i32 {
        if x > 0 { x } else { -x }
    }
}
",
        );
        let fns = analyze_file(f.path()).expect("analyze");
        let names: Vec<_> = fns.iter().map(|fc| fc.name.as_str()).collect();
        assert!(
            names.contains(&"Foo::bar"),
            "expected Foo::bar, got {names:?}"
        );
        assert!(
            names.contains(&"Foo::baz"),
            "expected Foo::baz, got {names:?}"
        );
        let baz = fns.iter().find(|f| f.name == "Foo::baz").unwrap();
        assert!(
            baz.cyclomatic >= 2.0,
            "baz should have CC >= 2, got {}",
            baz.cyclomatic
        );
    }

    // --- #[test] / #[cfg(test)] filtering ---

    #[test]
    fn test_functions_are_excluded() {
        // Kills: removing the `is_test_code(&node.attrs)` early return.
        let f = write_temp(
            r"
fn real() -> i32 { 42 }

#[test]
fn test_real() {
    assert_eq!(real(), 42);
}
",
        );
        let fns = analyze_file(f.path()).expect("analyze");
        let names: Vec<_> = fns.iter().map(|fc| fc.name.as_str()).collect();
        assert!(names.contains(&"real"), "production fn must be present");
        assert!(
            !names.contains(&"test_real"),
            "#[test] fn must be excluded, got: {names:?}"
        );
    }

    #[test]
    fn cfg_test_module_is_fully_excluded() {
        // Kills: removing the visit_item_mod override (all three functions
        // inside the module would otherwise appear).
        let f = write_temp(
            r"
fn real() -> i32 { 42 }

#[cfg(test)]
mod tests {
    use super::*;

    fn helper(x: i32) -> i32 { x + 1 }

    #[test]
    fn test_real() {
        assert_eq!(real(), 42);
    }
}
",
        );
        let fns = analyze_file(f.path()).expect("analyze");
        let names: Vec<_> = fns.iter().map(|fc| fc.name.as_str()).collect();
        assert!(names.contains(&"real"), "production fn must be present");
        assert!(
            !names.contains(&"helper"),
            "fn inside #[cfg(test)] mod must be excluded, got: {names:?}"
        );
        assert!(
            !names.contains(&"test_real"),
            "#[test] fn inside #[cfg(test)] mod must be excluded, got: {names:?}"
        );
    }

    #[test]
    fn non_cfg_test_module_functions_are_included() {
        // Kills: replacing visit_item_mod with () — a no-op body would skip
        // ALL module traversal, not just #[cfg(test)] ones.
        // Also kills: replacing is_cfg_test with `true` — everything would
        // look like a test module and be skipped.
        let f = write_temp(
            r"
mod inner {
    pub fn in_module() -> i32 { 1 }
}
",
        );
        let fns = analyze_file(f.path()).expect("analyze");
        let names: Vec<_> = fns.iter().map(|fc| fc.name.as_str()).collect();
        assert!(
            names.contains(&"in_module"),
            "fn inside a plain mod must be included, got: {names:?}"
        );
    }

    #[test]
    fn modules_gated_on_test_and_more_are_skipped() {
        let f = write_temp(
            r#"
#[cfg(all(test, feature = "integration"))]
mod integration {
    pub fn gated() -> i32 { 1 }
}
#[cfg(all(feature = "a", all(unix, test)))]
mod nested {
    pub fn nested_gated() -> i32 { 1 }
}
#[cfg(any(test, feature = "a"))]
mod either {
    pub fn either_fn() -> i32 { 1 }
}
#[cfg(not(test))]
mod production {
    pub fn not_test_fn() -> i32 { 1 }
}
#[cfg(all(unix, feature = "a"))]
mod plain_all {
    pub fn plain_all_fn() -> i32 { 1 }
}
#[cfg(all(test, true))]
mod with_bool {
    pub fn bool_gated() -> i32 { 1 }
}
#[cfg(all(test, 1 + 1))]
mod with_unparseable_term {
    pub fn unparseable_gated() -> i32 { 1 }
}
#[cfg(test,)]
mod trailing_comma {
    pub fn trailing_gated() -> i32 { 1 }
}
#[cfg(all(test, unix),)]
mod all_trailing_comma {
    pub fn all_trailing_gated() -> i32 { 1 }
}
#[cfg(r#test)]
mod raw_test {
    pub fn raw_gated() -> i32 { 1 }
}
#[cfg(r#all(r#test, unix))]
mod raw_all {
    pub fn raw_all_gated() -> i32 { 1 }
}
#[r#cfg(test)]
mod raw_cfg {
    pub fn raw_cfg_gated() -> i32 { 1 }
}
#[cfg(all())]
mod empty_all {
    pub fn empty_all_fn() -> i32 { 1 }
}
#[cfg_attr(unix, cfg(test))]
mod conditional {
    pub fn cfg_attr_fn() -> i32 { 1 }
}
#[cfg(test, unix)]
mod two_predicates {
    pub fn two_predicates_fn() -> i32 { 1 }
}
#[cfg(all(not(test), unix))]
mod all_not_test {
    pub fn all_not_test_fn() -> i32 { 1 }
}
#[cfg(nottest)]
mod other_name {
    pub fn other_name_fn() -> i32 { 1 }
}
#[custom(test)]
mod other_attribute {
    pub fn other_attribute_fn() -> i32 { 1 }
}
"#,
        );
        let fns = analyze_file(f.path()).expect("analyze");
        let names: Vec<_> = fns.iter().map(|fc| fc.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "either_fn",
                "not_test_fn",
                "plain_all_fn",
                "empty_all_fn",
                "cfg_attr_fn",
                "two_predicates_fn",
                "all_not_test_fn",
                "other_name_fn",
                "other_attribute_fn",
            ]
        );
    }

    #[test]
    fn cfg_test_on_a_single_function_or_impl_is_not_scored() {
        let f = write_temp(
            r"
#[cfg(test)]
fn gated_fn() -> i32 { 1 }
struct S;
#[cfg(test)]
impl S {
    fn gated_method(&self) -> i32 { 1 }
}
#[cfg(test)]
trait Fake { fn stub(&self) -> i32 { 1 } }
#[cfg(test)]
const _: () = { fn in_const() {} };
#[cfg(test)]
static CALL: fn() = { fn in_static() {} in_static };
#[tokio::test]
async fn runs() {}
#[cfg(not(test))]
fn shipped() -> i32 { 1 }
impl S {
    #[cfg(test)]
    fn peek(&self) -> i32 { 1 }
    fn kept(&self) -> i32 { 1 }
}
",
        );
        let fns = analyze_file(f.path()).expect("analyze");
        let names: Vec<_> = fns.iter().map(|fc| fc.name.as_str()).collect();
        assert_eq!(names, ["shipped", "S::kept"]);
        let source = std::fs::read_to_string(f.path()).expect("read");
        let all = analyze_source_with(f.path(), &source, 1.0, TestCode::Include).expect("analyze");
        assert_eq!(all.len(), 9, "{all:?}");
    }

    /// The files of a small crate that are in scope.
    fn in_scope(files: &[(&str, &str)]) -> Vec<String> {
        let dir = tempfile::tempdir().expect("tempdir");
        for (name, text) in files {
            let file = dir.path().join(name);
            std::fs::create_dir_all(file.parent().expect("parent")).expect("folder");
            std::fs::write(file, text).expect("write");
        }
        let excludes = ExcludeMatcher::member_only(&["tests/**", "**/*_tests.rs"]).expect("globs");
        let mut found: Vec<String> = rust_files_matching(dir.path(), &excludes)
            .iter()
            .map(|f| {
                let below = f.strip_prefix(dir.path()).expect("below");
                below.to_string_lossy().replace('\\', "/")
            })
            .collect();
        found.sort();
        found
    }

    #[test]
    fn files_that_only_tests_compile_are_out_of_scope() {
        let files = [
            (
                "src/lib.rs",
                "#[cfg(test)] mod fixtures; #[cfg(test)] mod parser_tests; mod parser;\n\
                 #[cfg(test)] #[path = \"odd/name.rs\"] mod other;\n\
                 mod inner { #[cfg(all(test, unix))] mod deep; }",
            ),
            ("src/fixtures.rs", "mod data; pub fn f() {}"),
            ("src/fixtures/data.rs", "pub fn f() {}"),
            ("src/parser_tests.rs", "mod cases;"),
            ("src/parser_tests/cases.rs", "pub fn f() {}"),
            ("src/parser.rs", "#[cfg(test)] mod samples; mod token;"),
            ("src/parser/samples.rs", "pub fn f() {}"),
            ("src/parser/token.rs", "pub fn f() {}"),
            ("src/odd/name.rs", "pub fn f() {}"),
            ("src/inner/deep.rs", "pub fn f() {}"),
        ];
        assert_eq!(
            in_scope(&files),
            ["src/lib.rs", "src/parser.rs", "src/parser/token.rs"]
        );
    }

    #[test]
    fn a_file_that_production_code_can_reach_stays_in_scope() {
        let files = [
            // Declared twice: for tests, and by another crate root without a gate.
            (
                "src/lib.rs",
                "#[cfg(test)] mod shared; #[cfg(any(test, feature = \"x\"))] mod helper;",
            ),
            (
                "src/main.rs",
                "mod shared; #[cfg(not(test))] mod live; #[cfg(test)] mod listed;",
            ),
            ("src/shared.rs", "mod part;"),
            ("src/shared/part.rs", "pub fn f() {}"),
            ("src/helper.rs", "pub fn f() {}"),
            ("src/live.rs", "pub fn f() {}"),
            ("src/listed.rs", "pub fn f() {}"),
            // A macro says nothing about when it applies.
            (
                "src/bin/tool.rs",
                "cfg_if! { if #[cfg(unix)] { #[path = \"x\"] mod os; mod beside; } }",
            ),
            ("src/bin/beside.rs", "pub fn f() {}"),
            // Nobody declares these two, and the third cannot be read.
            ("src/lost.rs", "#[cfg(test)] mod r#type; pub fn f() {}"),
            ("src/lost/type.rs", "pub fn f() {}"),
            ("src/broken.rs", "#[cfg(test)] mod below; fn ("),
            ("src/broken/below.rs", "pub fn f() {}"),
        ];
        let kept = in_scope(&files);
        let gone: Vec<&str> = files
            .iter()
            .map(|f| f.0)
            .filter(|f| !kept.iter().any(|k| k == f))
            .collect();
        assert_eq!(gone, ["src/listed.rs", "src/lost/type.rs"]);
    }

    #[test]
    fn a_file_gated_on_test_is_skipped() {
        let gated = write_temp(
            r#"#![cfg(all(test, feature = "integration"))]
fn gated() -> i32 { 1 }
"#,
        );
        assert!(
            analyze_file(gated.path()).expect("analyze").is_empty(),
            "a file gated on test has no rows"
        );
        let production = write_temp("#![cfg(not(test))]\nfn kept() -> i32 { 1 }\n");
        let fns = analyze_file(production.path()).expect("analyze");
        let names: Vec<_> = fns.iter().map(|fc| fc.name.as_str()).collect();
        assert_eq!(names, ["kept"]);
    }

    #[test]
    fn cfg_feature_module_is_not_skipped() {
        // Kills: replacing `&&` with `||` in is_cfg_test — that mutation
        // would make any `#[cfg(...)]` attribute look like #[cfg(test)],
        // causing #[cfg(feature = "...")] modules to be wrongly excluded.
        let f = write_temp(
            r#"
#[cfg(feature = "extra")]
mod extra {
    pub fn feature_fn() -> i32 { 1 }
}
"#,
        );
        let fns = analyze_file(f.path()).expect("analyze");
        let names: Vec<_> = fns.iter().map(|fc| fc.name.as_str()).collect();
        assert!(
            names.contains(&"feature_fn"),
            "#[cfg(feature = ...)] mod must not be skipped, got: {names:?}"
        );
    }

    #[test]
    fn only_test_attribute_is_filtered_not_other_attributes() {
        // A fn with an unrelated attribute (#[allow(...)]) must NOT be excluded.
        let f = write_temp(
            r"
#[allow(dead_code)]
fn allowed() -> i32 { 42 }
",
        );
        let fns = analyze_file(f.path()).expect("analyze");
        let names: Vec<_> = fns.iter().map(|fc| fc.name.as_str()).collect();
        assert!(
            names.contains(&"allowed"),
            "#[allow(...)] fn must not be excluded, got: {names:?}"
        );
    }

    // --- --exclude glob patterns ---

    #[test]
    fn analyze_tree_excludes_matching_files() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");

        // File that should be kept.
        let src = dir.path().join("src");
        fs::create_dir(&src).expect("mkdir src");
        fs::write(src.join("lib.rs"), "fn kept() -> i32 { 42 }").expect("write lib.rs");

        // File that should be excluded by the glob.
        let generated = dir.path().join("generated");
        fs::create_dir(&generated).expect("mkdir generated");
        fs::write(generated.join("proto.rs"), "fn excluded() -> i32 { 1 }")
            .expect("write proto.rs");

        let results = analyze_tree(dir.path(), &["generated/**"]).expect("analyze_tree");
        let names: Vec<_> = results.iter().map(|f| f.name.as_str()).collect();
        assert!(names.contains(&"kept"), "src/lib.rs fn must appear");
        assert!(
            !names.contains(&"excluded"),
            "generated/proto.rs fn must be excluded, got: {names:?}"
        );
    }

    #[test]
    fn analyze_tree_with_empty_excludes_keeps_all_files() {
        // Kills: accidentally filtering everything when excludes is empty.
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("lib.rs"), "fn foo() -> i32 { 1 }").expect("write");

        let results = analyze_tree(dir.path(), &[] as &[&str]).expect("analyze_tree");
        assert!(!results.is_empty(), "no excludes must keep all files");
    }

    #[test]
    fn invalid_exclude_pattern_returns_error() {
        // Kills: silently ignoring invalid patterns.
        let dir = tempfile::tempdir().expect("tempdir");
        let result = analyze_tree(dir.path(), &["[invalid"]);
        assert!(result.is_err(), "invalid glob must return an error");
    }

    // --- spec 40: two-base exclude matching ---

    fn matcher(
        member_only: &[&str],
        user: &[&str],
        workspace_root: Option<&str>,
    ) -> ExcludeMatcher {
        ExcludeMatcher::new(member_only, user, workspace_root.map(Path::new)).expect("valid globs")
    }

    fn check(
        m: &ExcludeMatcher,
        root: &str,
        file: &str,
    ) -> Exclusion {
        m.check(Path::new(root), Path::new(file))
    }

    #[test]
    fn a_user_glob_matches_the_workspace_relative_path() {
        let m = matcher(&[], &["agent/**"], Some("/ws"));
        let hit = check(&m, "/ws/agent", "/ws/agent/src/lib.rs");
        assert!(hit.excluded);
        assert_eq!(hit.user_globs, vec![0]);
    }

    #[test]
    fn a_user_glob_still_matches_the_member_relative_path() {
        let m = matcher(&[], &["src/generated/**"], Some("/ws"));
        let hit = check(&m, "/ws/agent", "/ws/agent/src/generated/gen.rs");
        assert!(hit.excluded);
        assert_eq!(hit.user_globs, vec![0]);
    }

    #[test]
    fn a_member_only_glob_never_matches_the_workspace_relative_path() {
        let m = matcher(&["tests/**"], &[], Some("/ws"));
        let hit = check(&m, "/ws/tests/harness", "/ws/tests/harness/src/lib.rs");
        assert!(!hit.excluded);
        assert_eq!(hit.user_globs, Vec::<usize>::new());
    }

    #[test]
    fn a_member_only_glob_matches_the_member_relative_path() {
        let m = matcher(&["tests/**"], &[], Some("/ws"));
        let hit = check(&m, "/ws/agent", "/ws/agent/tests/it.rs");
        assert!(hit.excluded);
        assert!(hit.user_globs.is_empty(), "a default is not a user glob");
    }

    #[test]
    fn a_user_glob_equal_to_a_default_gets_the_workspace_base() {
        let m = matcher(&["tests/**"], &["tests/**"], Some("/ws"));
        let hit = check(&m, "/ws/tests/harness", "/ws/tests/harness/src/lib.rs");
        assert!(hit.excluded);
        assert_eq!(hit.user_globs, vec![0]);
    }

    #[test]
    fn every_overlapping_user_glob_is_reported_once() {
        let m = matcher(
            &["src/**"],
            &["agent/**", "nope/**", "agent/src/**", "src/**"],
            Some("/ws"),
        );
        let hit = check(&m, "/ws/agent", "/ws/agent/src/lib.rs");
        assert!(hit.excluded);
        assert_eq!(hit.user_globs, vec![0, 2, 3]);
    }

    #[test]
    fn without_a_workspace_root_a_user_glob_is_member_relative_only() {
        let m = matcher(&[], &["agent/**"], None);
        let hit = check(&m, "/ws/agent", "/ws/agent/src/lib.rs");
        assert!(!hit.excluded);
        assert_eq!(hit.user_globs, Vec::<usize>::new());
    }

    #[test]
    fn a_file_outside_the_workspace_root_uses_the_member_base_only() {
        let m = matcher(&[], &["outside/**", "src/**"], Some("/ws"));
        let hit = check(&m, "/elsewhere/outside", "/elsewhere/outside/src/lib.rs");
        assert!(hit.excluded);
        assert_eq!(hit.user_globs, vec![1]);
    }

    #[test]
    fn the_matcher_remembers_which_user_globs_ever_matched() {
        let m = matcher(
            &["tests/**"],
            &["agent/**", "nope/**", "src/**"],
            Some("/ws"),
        );
        assert_eq!(m.user_globs_matched(), [false, false, false]);
        let _ = check(&m, "/ws/agent", "/ws/agent/src/lib.rs");
        assert_eq!(m.user_globs_matched(), [true, false, true]);
        let _ = check(&m, "/ws/nope", "/ws/nope/lib.rs");
        assert_eq!(m.user_globs_matched(), [true, true, true]);
    }

    #[test]
    fn rust_files_skips_what_its_globs_match() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("src")).expect("mkdir");
        fs::create_dir_all(dir.path().join("gen")).expect("mkdir");
        fs::write(dir.path().join("src/a.rs"), "fn a() {}").expect("write");
        fs::write(dir.path().join("gen/b.rs"), "fn b() {}").expect("write");
        let files = rust_files(dir.path(), &["gen/**"]).expect("valid glob");
        assert_eq!(files, vec![dir.path().join("src/a.rs")]);
        assert!(rust_files(dir.path(), &["[invalid"]).is_err());
    }

    #[test]
    fn an_invalid_user_glob_is_an_error() {
        assert!(ExcludeMatcher::new(&[] as &[&str], &["[invalid"], None).is_err());
    }

    #[test]
    fn a_workspace_walk_drops_a_member_by_its_workspace_relative_path() {
        use std::fs;
        let ws = tempfile::tempdir().expect("tempdir");
        let member = ws.path().join("agent");
        fs::create_dir_all(member.join("src")).expect("mkdir");
        fs::write(member.join("src/lib.rs"), "fn gone() {}").expect("write");
        let other = ws.path().join("crates/rules");
        fs::create_dir_all(other.join("src")).expect("mkdir");
        fs::write(other.join("src/lib.rs"), "fn kept() {}").expect("write");
        let m = ExcludeMatcher::new(&[] as &[&str], &["agent/**"], Some(ws.path()))
            .expect("valid globs");

        assert_eq!(rust_files_matching(&member, &m), Vec::<PathBuf>::new());
        assert_eq!(rust_files_matching(&other, &m).len(), 1);
        let fns = analyze_tree_matching(&member, &m, 1.0);
        assert!(fns.is_empty(), "got: {fns:?}");
    }

    #[test]
    fn a_cached_workspace_walk_drops_a_member_by_its_workspace_relative_path() {
        use crate::cache::complexity::{ComplexityCache, Executable, Header};
        use std::fs;
        let ws = tempfile::tempdir().expect("tempdir");
        let member = ws.path().join("agent");
        fs::create_dir_all(member.join("src/generated")).expect("mkdir");
        fs::write(member.join("src/lib.rs"), "fn kept() {}").expect("write");
        fs::write(member.join("src/generated/gen.rs"), "fn gone() {}").expect("write");
        let cache = ComplexityCache::empty(Header {
            executable: Executable {
                path: "/x".to_owned(),
                len: 1,
                mtime_ns: 1,
            },
            try_weight: 1.0,
        });
        let m = ExcludeMatcher::new(&[] as &[&str], &["agent/src/generated/**"], Some(ws.path()))
            .expect("valid globs");

        let analysis = analyze_tree_cached(&member, &m, &cache);

        let names: Vec<&str> = analysis.functions.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["kept"]);
        assert_eq!(analysis.records.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_directory_is_skipped_and_the_walk_goes_on() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("lib.rs"), "fn kept() {}").expect("write");
        let locked = dir.path().join("locked");
        fs::create_dir(&locked).expect("mkdir");
        fs::write(locked.join("hidden.rs"), "fn hidden() {}").expect("write");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("chmod");
        if fs::read_dir(&locked).is_ok() {
            // Root ignores the mode, so there is no walk error to provoke.
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("chmod back");
            return;
        }

        let files = rust_files_matching(dir.path(), &ExcludeMatcher::default());

        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("chmod back");
        assert_eq!(files, vec![dir.path().join("lib.rs")]);
    }

    /// One path component drawn from a small alphabet, so generated globs
    /// and generated paths actually meet.
    fn component() -> impl Strategy<Value = String> {
        prop::sample::select(vec!["ws", "agent", "src", "tests", "gen", "x"])
            .prop_map(str::to_owned)
    }

    fn rel_path() -> impl Strategy<Value = Vec<String>> {
        prop::collection::vec(component(), 1..5)
    }

    fn glob() -> impl Strategy<Value = String> {
        (prop::collection::vec(component(), 0..3), any::<bool>()).prop_map(|(parts, deep)| {
            let mut glob = if deep {
                "**/".to_owned()
            } else {
                String::new()
            };
            glob.push_str(&parts.join("/"));
            glob.push_str(if parts.is_empty() { "**" } else { "/**" });
            glob
        })
    }

    proptest! {
        #[test]
        fn the_workspace_base_never_changes_a_single_path_run(
            member_only in prop::collection::vec(glob(), 0..3),
            user in prop::collection::vec(glob(), 0..3),
            below in rel_path(),
        ) {
            let root = Path::new("/r");
            let file = root.join(below.join("/")).with_extension("rs");
            let m = ExcludeMatcher::new(&member_only, &user, None).expect("valid");
            let all: Vec<&String> = member_only.iter().chain(&user).collect();
            let flat = build_exclude_set(&all).expect("valid");
            let rel = file.strip_prefix(root).expect("below root");
            prop_assert_eq!(m.check(root, &file).excluded, flat.is_match(rel));
        }

        #[test]
        fn the_workspace_base_only_adds_exclusions(
            member_only in prop::collection::vec(glob(), 0..3),
            user in prop::collection::vec(glob(), 0..3),
            member in rel_path(),
            below in rel_path(),
        ) {
            let ws = Path::new("/w");
            let root = ws.join(member.join("/"));
            let file = root.join(below.join("/")).with_extension("rs");
            let with_root = ExcludeMatcher::new(&member_only, &user, Some(ws)).expect("valid");
            let without = ExcludeMatcher::new(&member_only, &user, None).expect("valid");
            let narrow = without.check(&root, &file);
            let wide = with_root.check(&root, &file);
            prop_assert!(!narrow.excluded || wide.excluded);
            prop_assert!(narrow.user_globs.iter().all(|i| wide.user_globs.contains(i)));
        }
    }

    /// One statement of a generated function body, with what it contributes
    /// to the *enclosing* function: fixed-cost decision points and `?`
    /// operators. Closures and nested items contribute nothing, whatever
    /// they contain.
    struct Fragment {
        src: &'static str,
        decisions: usize,
        tries: usize,
    }

    const fn frag(
        src: &'static str,
        decisions: usize,
        tries: usize,
    ) -> Fragment {
        Fragment {
            src,
            decisions,
            tries,
        }
    }

    const FRAGMENTS: [Fragment; 13] = [
        frag("x;", 0, 0),
        frag("if a {}", 1, 0),
        frag("if a {} else if b {}", 2, 0),
        frag("let _ = a && b;", 1, 0),
        frag("let _ = a || b;", 1, 0),
        frag("for _ in v {}", 1, 0),
        frag("while a {}", 1, 0),
        frag("loop { break; }", 1, 0),
        frag("f()?;", 0, 1),
        frag("let _ = g(h()?)?;", 0, 2),
        frag("match f()? { _ => {} }", 1, 1),
        frag("let _ = |y: i32| f(y)?;", 0, 0),
        frag("fn inner() -> R { f()?; if a {} Ok(()) }", 0, 0),
    ];

    /// Concatenate the picked fragments into a body; return it with its
    /// total decision points and `?` operators.
    fn assemble(picks: &[usize]) -> (String, usize, usize) {
        picks.iter().map(|&i| &FRAGMENTS[i]).fold(
            (String::new(), 0, 0),
            |(mut src, decisions, tries), frag| {
                src.push_str(frag.src);
                src.push(' ');
                (src, decisions + frag.decisions, tries + frag.tries)
            },
        )
    }

    fn cc_of_body(
        body: &str,
        try_weight: f64,
    ) -> f64 {
        let block: syn::Block = syn::parse_str(&format!("{{ {body} }}")).expect("body must parse");
        count_cyclomatic(&block, try_weight)
    }

    fn picks() -> impl Strategy<Value = Vec<usize>> {
        prop::collection::vec(0..FRAGMENTS.len(), 0..12)
    }

    proptest! {
        /// Spec 43: measuring signals never moves CC, whatever the body.
        #[test]
        fn signals_never_change_cyclomatic_complexity(picks in picks()) {
            let (body, _, _) = assemble(&picks);
            let source = format!("fn f(x: Option<i32>) -> Option<i32> {{ {body} }}");
            let analysed = analyze_source(Path::new("lib.rs"), &source, 1.0).expect("valid");
            prop_assert_eq!(analysed[0].cyclomatic.to_bits(), cc_of_body(&body, 1.0).to_bits());
        }

        /// Weighting `?` shifts CC by exactly `w` per `?`, and the weight-0
        /// count is the fixed-cost decision points alone.
        #[test]
        fn cc_at_weight_is_cc_at_zero_plus_weight_per_try(picks in picks(), w in 0.0f64..10.0) {
            let (body, decisions, tries) = assemble(&picks);
            let at_zero = cc_of_body(&body, 0.0);
            prop_assert_eq!(at_zero, (1 + decisions) as f64);
            // Exact: the weight is applied once, as a product, so there is no
            // per-occurrence rounding for a tolerance to absorb.
            prop_assert_eq!(cc_of_body(&body, w), at_zero + w * tries as f64);
        }

        /// Weight 1.0 is classical `McCabe`: an exact integer count.
        #[test]
        fn weight_one_reproduces_the_integer_count(picks in picks()) {
            let (body, decisions, tries) = assemble(&picks);
            prop_assert_eq!(cc_of_body(&body, 1.0), (1 + decisions + tries) as f64);
        }

        /// The weight scales increments, never the base path.
        #[test]
        fn cc_never_drops_below_one(picks in picks(), w in 0.0f64..10.0) {
            let (body, _, _) = assemble(&picks);
            prop_assert!(cc_of_body(&body, w) >= 1.0);
        }

        /// A heavier `?` never makes a function simpler.
        #[test]
        fn cc_is_monotone_in_the_weight(picks in picks(), a in 0.0f64..10.0, b in 0.0f64..10.0) {
            let (body, _, _) = assemble(&picks);
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            prop_assert!(cc_of_body(&body, lo) <= cc_of_body(&body, hi));
        }
    }

    #[test]
    fn a_file_named_as_the_root_is_keyed_by_its_own_path() {
        let canonical = Path::new("/p/src/lib.rs");
        assert_eq!(
            cache_key(
                Path::new("src/lib.rs"),
                Path::new("src/lib.rs"),
                Some(canonical)
            ),
            Some(canonical.to_path_buf()),
            "no trailing separator"
        );
        assert_eq!(
            cache_key(
                Path::new("./src/a.rs"),
                Path::new("."),
                Some(Path::new("/p"))
            ),
            Some(PathBuf::from("/p/src/a.rs"))
        );
        assert_eq!(cache_key(Path::new("src/a.rs"), Path::new("."), None), None);
        assert_eq!(
            cache_key(
                Path::new("/elsewhere/a.rs"),
                Path::new("/p"),
                Some(Path::new("/p"))
            ),
            None
        );
    }

    #[test]
    fn a_walk_that_includes_test_code_does_not_use_the_cache() {
        use crate::cache::complexity::{ComplexityCache, Executable, Header};
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(dir.path().join("a.rs"), "#[test] fn t() {}").expect("write");
        let cache = ComplexityCache::empty(Header {
            executable: Executable::current().expect("executable"),
            try_weight: 1.0,
        });
        let excludes = ExcludeMatcher::default();
        assert_eq!(
            walk_tree(dir.path(), &excludes, 1.0, Some(&cache))
                .records
                .len(),
            1
        );
        let excludes = excludes.with_test_code(TestCode::Include);
        let walk = walk_tree(dir.path(), &excludes, 1.0, Some(&cache));
        assert_eq!((walk.functions.len(), walk.records.len()), (1, 0));
    }

    #[test]
    fn a_missing_source_produces_no_functions_or_cache_record() {
        use crate::cache::complexity::{ComplexityCache, Executable, Header};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.rs");
        let cache = ComplexityCache::empty(Header {
            executable: Executable {
                path: "/x".to_owned(),
                len: 1,
                mtime_ns: 1,
            },
            try_weight: 1.0,
        });
        assert!(
            analyze_walked_file(&path, 1.0, Some((&cache, path.clone())), TestCode::Skip).is_none()
        );
    }

    #[test]
    fn a_walk_names_every_file_and_the_ones_that_failed() {
        use crate::cache::complexity::{ComplexityCache, Executable, Header};
        let dir = tempfile::tempdir().expect("temp dir");
        for (name, source) in [
            ("empty.rs", ""),
            ("good.rs", "fn a() {}\n"),
            ("broken.rs", "fn b() {\n"),
        ] {
            std::fs::write(dir.path().join(name), source).expect("write");
        }
        let cache = ComplexityCache::empty(Header {
            executable: Executable {
                path: "/x".to_owned(),
                len: 1,
                mtime_ns: 1,
            },
            try_weight: 1.0,
        });
        for (cache, records) in [(None, 0), (Some(&cache), 2)] {
            let mut walk = walk_tree(dir.path(), &ExcludeMatcher::default(), 1.0, cache);
            walk.files.sort();
            let files = ["broken.rs", "empty.rs", "good.rs"].map(|name| dir.path().join(name));
            assert_eq!(walk.files, files);
            assert_eq!(walk.failed, files[..1]);
            assert_eq!(walk.functions.len(), 1);
            assert_eq!(walk.records.len(), records);
        }
    }

    #[test]
    fn a_file_with_no_key_is_parsed_and_not_stored() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("a.rs");
        std::fs::write(&file, "fn a() { if true {} }\n").expect("write");
        let (fns, record) = analyze_walked_file(&file, 1.0, None, TestCode::Skip).expect("parses");
        assert_eq!(fns.len(), 1);
        assert!((fns[0].cyclomatic - 2.0).abs() < f64::EPSILON);
        assert!(record.is_none());
    }

    #[test]
    fn the_cached_walk_uses_the_caches_own_weight() {
        use crate::cache::complexity::{ComplexityCache, Executable, Header};
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(
            dir.path().join("a.rs"),
            "fn a() -> Option<()> { None?; None }\n",
        )
        .expect("write");
        let cache = ComplexityCache::empty(Header {
            executable: Executable {
                path: "/x".to_owned(),
                len: 1,
                mtime_ns: 1,
            },
            try_weight: 0.5,
        });
        let analysis = analyze_tree_cached(dir.path(), &ExcludeMatcher::default(), &cache);
        assert!((analysis.functions[0].cyclomatic - 1.5).abs() < f64::EPSILON);
    }

    /// One generated source file: a name and a body for each of its
    /// functions, each body a run of `if`s.
    fn generated_tree() -> impl Strategy<Value = Vec<Vec<usize>>> {
        proptest::collection::vec(proptest::collection::vec(0usize..4, 0..3), 1..5)
    }

    fn write_tree(
        root: &Path,
        files: &[Vec<usize>],
    ) {
        use std::fmt::Write as _;
        for (i, fns) in files.iter().enumerate() {
            let mut source = String::new();
            for (j, ifs) in fns.iter().enumerate() {
                writeln!(source, "fn f{i}_{j}(x: i32) {{").expect("a String");
                for k in 0..*ifs {
                    // Alternate flat and nested conditionals, and leave a
                    // panic site in some, so the signals vary too (spec 43).
                    if k % 2 == 0 {
                        writeln!(source, "    if x > {k} {{ }}").expect("a String");
                    } else {
                        writeln!(
                            source,
                            "    if x > {k} {{ if x < 9 {{ x.checked_add(1).unwrap(); }} }}"
                        )
                        .expect("a String");
                    }
                }
                source.push_str("}\n");
            }
            std::fs::write(root.join(format!("m{i}.rs")), source).expect("write");
        }
    }

    /// (file, name, start, end, cc bits, signals, spans): everything a
    /// report reads.
    type Row = (PathBuf, String, usize, usize, u64, Signals, Spans);

    fn rows(fns: &[FunctionComplexity]) -> Vec<Row> {
        fns.iter()
            .map(|f| {
                (
                    f.file.clone(),
                    f.name.clone(),
                    f.start_line,
                    f.end_line,
                    f.cyclomatic.to_bits(),
                    f.signals,
                    f.spans.clone(),
                )
            })
            .collect()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]

        /// The rows compare signals and spans too (spec 43).
        #[test]
        fn a_cached_analysis_equals_an_uncached_one(
            first in generated_tree(),
            edits in generated_tree(),
        ) {
            use crate::cache::complexity::{ComplexityCache, Executable, Header};
            let dir = tempfile::tempdir().expect("temp dir");
            let root = dir.path().join("src");
            std::fs::create_dir_all(&root).expect("mkdir");
            let file = dir.path().join("cache.json");
            let header = Header {
                executable: Executable { path: "/x".to_owned(), len: 1, mtime_ns: 1 },
                try_weight: 1.0,
            };
            write_tree(&root, &first);
            // Cold, warm, then after rewriting some files (edits may also
            // add files): the cached analysis matches the uncached one, in
            // the same order, every time.
            for round in 0..3 {
                if round == 2 {
                    write_tree(&root, &edits);
                }
                let cache = ComplexityCache::load(&file, header.clone());
                let cached = analyze_tree_cached(&root, &ExcludeMatcher::default(), &cache);
                let plain = analyze_tree_weighted(&root, &[] as &[&str], 1.0).expect("walks");
                prop_assert_eq!(rows(&cached.functions), rows(&plain));
                cache.save(&file, std::slice::from_ref(&root), cached.records).expect("writable");
            }
        }

        /// Spec 43: a warm cache hands back exactly the signals and spans a
        /// fresh analysis computes.
        #[test]
        fn cached_and_uncached_analyses_agree_on_signals(files in generated_tree()) {
            use crate::cache::complexity::{ComplexityCache, Executable, Header};
            let dir = tempfile::tempdir().expect("temp dir");
            let root = dir.path().join("src");
            std::fs::create_dir_all(&root).expect("mkdir");
            let file = dir.path().join("cache.json");
            let header = Header {
                executable: Executable { path: "/x".to_owned(), len: 1, mtime_ns: 1 },
                try_weight: 1.0,
            };
            write_tree(&root, &files);
            let cold = ComplexityCache::load(&file, header.clone());
            let first = analyze_tree_cached(&root, &ExcludeMatcher::default(), &cold);
            cold.save(&file, std::slice::from_ref(&root), first.records).expect("writable");
            let warm = ComplexityCache::load(&file, header);
            let cached = analyze_tree_cached(&root, &ExcludeMatcher::default(), &warm);
            let plain = analyze_tree_weighted(&root, &[] as &[&str], 1.0).expect("walks");
            let signals = |fns: &[FunctionComplexity]| -> Vec<(String, Signals, Spans)> {
                fns.iter().map(|f| (f.name.clone(), f.signals, f.spans.clone())).collect()
            };
            prop_assert_eq!(signals(&cached.functions), signals(&plain));
        }
    }
}
