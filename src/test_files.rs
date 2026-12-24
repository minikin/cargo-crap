//! Files that only tests compile.
//!
//! `#[cfg(test)] mod fixtures;` puts test code into a file that says nothing
//! about it, and the file name is no help either. The module tree is: a file
//! is test code when every declaration that leads to it is gated on `test`.
//! A file that no declaration names is a crate root, or something this module
//! cannot see, and stays in scope.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use proc_macro2::{TokenStream, TokenTree};
use rayon::prelude::*;
use syn::ext::IdentExt;
use syn::visit::{self, Visit};

use crate::complexity::is_cfg_test;

/// The files among `files` that are compiled only under `cargo test`.
///
/// A file that syn cannot parse declares its modules without a gate.
pub(crate) fn test_only(files: &[PathBuf]) -> HashSet<PathBuf> {
    test_only_in(files, |file| std::fs::read(file).ok())
}

/// [`test_only`] with the content that `read` gives each file, which need not
/// be the one on disk. A file it does not give declares nothing.
pub(crate) fn test_only_in(
    files: &[PathBuf],
    read: impl Fn(&Path) -> Option<Vec<u8>> + Sync,
) -> HashSet<PathBuf> {
    let known: HashSet<&Path> = files.iter().map(PathBuf::as_path).collect();
    let declared: HashMap<&Path, Declarations> = files
        .par_iter()
        .filter_map(|file| Some((file.as_path(), declarations(file, &read(file)?, &known)?)))
        .collect();
    let named: HashSet<&Path> = declared
        .values()
        .flat_map(|d| d.gated.iter().chain(&d.plain))
        .map(PathBuf::as_path)
        .collect();
    // Everything that a crate root reaches without a gate is production code.
    // Cargo builds a target root whoever else declares it.
    let mut production: HashSet<&Path> = known
        .iter()
        .copied()
        .filter(|file| !named.contains(file) || is_target_root(file))
        .collect();
    let mut open: Vec<&Path> = production.iter().copied().collect();
    while let Some(file) = open.pop() {
        for next in declared.get(file).into_iter().flat_map(|d| &d.plain) {
            if production.insert(next) {
                open.push(next);
            }
        }
    }
    named
        .difference(&production)
        .map(|file| file.to_path_buf())
        .collect()
}

/// Whether Cargo builds `file` as a target of its own by its name.
fn is_target_root(file: &Path) -> bool {
    let in_folder = |name| file.parent().is_some_and(|folder| folder.ends_with(name));
    let own_folder = file.parent().and_then(Path::parent);
    let in_own_folder =
        file.ends_with("main.rs") && own_folder.is_some_and(|bin| bin.ends_with("src/bin"));
    in_own_folder
        || file.ends_with("build.rs")
        || in_folder("src/bin")
        || ["src/lib.rs", "src/main.rs"]
            .iter()
            .any(|root| file.ends_with(root))
}

/// The files that one file declares as modules or includes.
#[derive(Default)]
struct Declarations {
    gated: Vec<PathBuf>,
    plain: Vec<PathBuf>,
}

fn declarations(
    file: &Path,
    bytes: &[u8],
    known: &HashSet<&Path>,
) -> Option<Declarations> {
    let source = String::from_utf8_lossy(bytes);
    if !may_declare(&source) {
        return None;
    }
    let parent = file.parent()?;
    let own_folder = parent.join(file.file_stem()?);
    let is_root = ["mod.rs", "lib.rs", "main.rs"]
        .iter()
        .any(|name| file.ends_with(name));
    let mut visitor = ModuleVisitor {
        // `foo.rs` keeps its modules in `foo/`. A crate root of another name,
        // or a file named by `#[path]`, keeps them beside itself.
        folders: if is_root {
            vec![parent.to_path_buf()]
        } else {
            vec![own_folder, parent.to_path_buf()]
        },
        parent,
        known,
        gated: false,
        inline: false,
        out: Declarations::default(),
    };
    match syn::parse_file(&source) {
        Ok(syntax) => visitor.visit_file(&syntax),
        Err(_) => match source.parse() {
            Ok(tokens) => visitor.declare_in_tokens(tokens, false),
            Err(_) => visitor.declare_in_text(&source),
        },
    }
    Some(visitor.out)
}

/// Whether `source` can hold a `mod name;` or an `include!`. The complexity
/// cache spares most files a parse, and this keeps it that way: few files
/// name another one.
fn may_declare(source: &str) -> bool {
    source.contains("include!")
        || source.split("mod").skip(1).any(|rest| {
            // A comment can stand in for the space.
            rest.starts_with(|c: char| c.is_whitespace() || c == '/')
                && rest
                    .find([';', '{'])
                    .is_some_and(|end| rest[end..].starts_with(';'))
        })
}

struct ModuleVisitor<'a> {
    folders: Vec<PathBuf>,
    parent: &'a Path,
    known: &'a HashSet<&'a Path>,
    gated: bool,
    inline: bool,
    out: Declarations,
}

impl ModuleVisitor<'_> {
    /// Record the file of `mod name;`. When two files could be meant, a gate
    /// counts only for the first one, and its absence for both: a doubt keeps
    /// a file in scope.
    fn declare(
        &mut self,
        name: &str,
        path: Option<&str>,
        gated: bool,
    ) {
        let candidates: Vec<PathBuf> = match path {
            Some(path) if !self.inline => vec![self.parent.join(path)],
            Some(path) => self.folders.iter().map(|f| f.join(path)).collect(),
            None => self
                .folders
                .iter()
                .flat_map(|f| [f.join(format!("{name}.rs")), f.join(name).join("mod.rs")])
                .collect(),
        };
        let mut found = candidates
            .iter()
            .map(|file| without_dots(file))
            .filter(|file| self.known.contains(file.as_path()));
        if gated {
            self.out.gated.extend(found.next());
        } else {
            self.out.plain.extend(found);
        }
    }

    /// Record every `mod name;` in text with, say, an unclosed brace.
    fn declare_in_text(
        &mut self,
        source: &str,
    ) {
        for rest in source.split("mod").skip(1) {
            if let Some((name, _)) = rest.split_once(';') {
                let name = name.trim();
                self.declare(name.strip_prefix("r#").unwrap_or(name), None, false);
            }
        }
    }

    /// Record the file of `include!("...")`. A gate on the call is not looked
    /// for, so the file stays in scope.
    fn include(
        &mut self,
        tokens: TokenStream,
    ) {
        if let Some(path) = string(tokens) {
            let file = without_dots(&self.parent.join(path));
            self.out
                .plain
                .extend(self.known.get(file.as_path()).map(|f| f.to_path_buf()));
        }
    }

    /// Record every `mod name;`, `path = "..."` and `include!("...")` in
    /// tokens that syn does not take apart, such as the arguments of `cfg_if!`.
    fn declare_in_tokens(
        &mut self,
        tokens: TokenStream,
        gated: bool,
    ) {
        let trees: Vec<TokenTree> = tokens.into_iter().collect();
        for three in trees.windows(3) {
            match three {
                [
                    TokenTree::Ident(word),
                    TokenTree::Ident(name),
                    TokenTree::Punct(end),
                ] if word == "mod" && end.as_char() == ';' => {
                    self.declare(&module_name(name), None, gated);
                },
                [
                    TokenTree::Ident(word),
                    TokenTree::Punct(_),
                    TokenTree::Literal(value),
                ] if word == "path" => {
                    if let Some(path) = string(TokenTree::from(value.clone()).into()) {
                        self.declare("", Some(&path), gated);
                    }
                },
                [
                    TokenTree::Ident(word),
                    TokenTree::Punct(_),
                    TokenTree::Group(group),
                ] if word == "include" => self.include(group.stream()),
                _ => {},
            }
        }
        for tree in trees {
            if let TokenTree::Group(group) = tree {
                self.declare_in_tokens(group.stream(), gated);
            }
        }
    }
}

impl<'ast> Visit<'ast> for ModuleVisitor<'_> {
    fn visit_file(
        &mut self,
        node: &'ast syn::File,
    ) {
        self.gated = is_cfg_test(&node.attrs);
        visit::visit_file(self, node);
    }

    fn visit_item_mod(
        &mut self,
        node: &'ast syn::ItemMod,
    ) {
        let gated = self.gated || is_cfg_test(&node.attrs);
        for attr in &node.attrs {
            if let syn::Meta::List(list) = &attr.meta
                && list.path.is_ident("cfg_attr")
            {
                self.declare_in_tokens(list.tokens.clone(), gated);
            }
        }
        let (name, path) = (module_name(&node.ident), path_attribute(&node.attrs));
        if node.content.is_none() {
            self.declare(&name, path.as_deref(), gated);
            return;
        }
        let below = path.unwrap_or(name);
        let folders = self.folders.iter().map(|f| f.join(&below)).collect();
        let outer = (
            std::mem::replace(&mut self.folders, folders),
            std::mem::replace(&mut self.gated, gated),
            std::mem::replace(&mut self.inline, true),
        );
        visit::visit_item_mod(self, node);
        (self.folders, self.gated, self.inline) = outer;
    }

    fn visit_macro(
        &mut self,
        node: &'ast syn::Macro,
    ) {
        if node
            .path
            .segments
            .last()
            .is_some_and(|s| s.ident == "include")
        {
            self.include(node.tokens.clone());
        }
        self.declare_in_tokens(node.tokens.clone(), false);
    }
}

/// The name without the `r#` of a raw identifier, as the file has it.
fn module_name(ident: &proc_macro2::Ident) -> String {
    ident.unraw().to_string()
}

/// The value of a single string literal.
fn string(tokens: TokenStream) -> Option<String> {
    syn::parse2::<syn::LitStr>(tokens)
        .ok()
        .map(|text| text.value())
}

/// The value of `#[path = "..."]`.
fn path_attribute(attrs: &[syn::Attribute]) -> Option<String> {
    attrs.iter().find_map(|attr| match &attr.meta {
        syn::Meta::NameValue(pair) if pair.path.is_ident("path") => match &pair.value {
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(text),
                ..
            }) => Some(text.value()),
            _ => None,
        },
        _ => None,
    })
}

/// `a/../b` is `b`, as the walk spells it.
fn without_dots(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        if part.as_os_str() == ".." && out.file_name().is_some() {
            out.pop();
        } else if part.as_os_str() != "." || out.as_os_str().is_empty() {
            out.push(part);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The files that `test_only` drops from a crate holding `files`.
    fn dropped(files: &[(&str, &str)]) -> Vec<String> {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths: Vec<PathBuf> = files
            .iter()
            .map(|(name, text)| {
                let file = dir.path().join(name);
                std::fs::create_dir_all(file.parent().expect("parent")).expect("folder");
                std::fs::write(&file, text).expect("write");
                file
            })
            .collect();
        let mut found: Vec<String> = test_only(&paths)
            .iter()
            .map(|file| {
                let below = file.strip_prefix(dir.path()).expect("below");
                below.to_string_lossy().replace('\\', "/")
            })
            .collect();
        found.sort();
        found
    }

    #[test]
    fn a_path_of_unknown_condition_counts_as_not_gated() {
        let gated = "#[cfg(test)] mod shared;";
        let shared = ("src/shared.rs", "pub fn f() {}");
        assert_eq!(dropped(&[("src/lib.rs", gated), shared]), ["src/shared.rs"]);
        for production in [
            "#[cfg_attr(unix, path = \"shared.rs\")] mod os;",
            "cfg_if! { if #[cfg(unix)] { #[path = \"shared.rs\"] mod os; } }",
            "cfg_if! { if #[cfg(unix)] { mod shared; } }",
            "include!(\"shared.rs\");",
            "cfg_if! { if #[cfg(unix)] { include!(\"shared.rs\"); } }",
            // syn cannot parse this one, though it has tokens.
            "mod shared; fn = 1;",
            // These two have no tokens either.
            "mod shared; fn main() {",
            "pub mod r#shared ; fn main() {",
        ] {
            let files = [("src/lib.rs", gated), ("src/main.rs", production), shared];
            assert_eq!(dropped(&files), Vec::<String>::new(), "{production}");
        }
    }

    #[test]
    fn a_conditional_path_keeps_the_gate_of_its_module() {
        let lib = "#[cfg(test)] #[cfg_attr(unix, path = \"unix.rs\")] mod os;";
        let files = [("src/lib.rs", lib), ("src/unix.rs", ""), ("src/os.rs", "")];
        assert_eq!(dropped(&files), ["src/os.rs", "src/unix.rs"]);
    }

    #[test]
    fn macro_tokens_that_name_no_module_leave_the_gate_alone() {
        let gated = "#[cfg(test)] mod shared;";
        for tokens in [
            "note! { let shared; }",
            "note! { mod shared, }",
            "note! { file = \"shared.rs\" }",
            "note! { print!(\"shared.rs\") }",
        ] {
            let files = [
                ("src/lib.rs", gated),
                ("src/main.rs", &format!("mod other; {tokens}")),
                ("src/shared.rs", ""),
            ];
            assert_eq!(dropped(&files), ["src/shared.rs"], "{tokens}");
        }
    }

    #[test]
    fn a_path_attribute_is_relative_to_the_folder_of_its_file() {
        let files = [
            ("src/lib.rs", "mod a;"),
            ("src/a.rs", "#[cfg(test)] #[path = \"x.rs\"] mod y;"),
            ("src/x.rs", ""),
            ("src/a/x.rs", ""),
        ];
        assert_eq!(dropped(&files), ["src/x.rs"]);
    }

    #[test]
    fn only_a_path_attribute_names_a_file() {
        let lib = "#[cfg(test)] #[doc = \"other.rs\"] mod shared;";
        let files = [
            ("src/lib.rs", lib),
            ("src/shared.rs", ""),
            ("src/other.rs", ""),
        ];
        assert_eq!(dropped(&files), ["src/shared.rs"]);
    }

    #[test]
    fn a_main_file_outside_the_target_folders_is_no_root() {
        let lib = "#[cfg(test)] #[path = \"fake/main.rs\"] mod fake;";
        let files = [("src/lib.rs", lib), ("src/fake/main.rs", "")];
        assert_eq!(dropped(&files), ["src/fake/main.rs"]);
    }

    #[test]
    fn a_target_root_is_production_code_whoever_declares_it() {
        let tests = "#[cfg(test)] #[path = \"main.rs\"] mod cli;\n\
                     #[cfg(test)] #[path = \"bin/tool.rs\"] mod tool;\n\
                     #[cfg(test)] #[path = \"bin/big/main.rs\"] mod big;\n\
                     #[cfg(test)] #[path = \"../build.rs\"] mod build;\n\
                     #[cfg(test)] #[path = \"binary/x.rs\"] mod x;";
        let files = [
            ("src/lib.rs", tests),
            (
                "src/main.rs",
                "mod args; #[cfg(test)] #[path = \"lib.rs\"] mod library;",
            ),
            ("src/args.rs", ""),
            ("src/bin/tool.rs", ""),
            ("src/bin/big/main.rs", "mod part;"),
            ("src/bin/big/part.rs", ""),
            ("build.rs", ""),
            ("src/binary/x.rs", ""),
        ];
        assert_eq!(dropped(&files), ["src/binary/x.rs"]);
    }

    #[test]
    fn a_module_is_found_where_rustc_looks_for_it() {
        let files = [
            (
                "src/lib.rs",
                "#[cfg(test)] #[path = \"./a/../b.rs\"] mod x; mod sub;",
            ),
            ("src/b.rs", ""),
            (
                "src/sub/mod.rs",
                "#[cfg(test)] mod beside; #[cfg(test)] mod folder;\n\
                 mod inline { #[cfg(test)] #[path = \"odd.rs\"] mod y; }",
            ),
            ("src/sub/beside.rs", ""),
            ("src/sub/folder/mod.rs", ""),
            ("src/sub/inline/odd.rs", ""),
            // Same names where no declaration points.
            ("src/beside.rs", ""),
            ("src/sub/odd.rs", ""),
            ("src/sub/mod/beside.rs", ""),
        ];
        assert_eq!(
            dropped(&files),
            [
                "src/b.rs",
                "src/sub/beside.rs",
                "src/sub/folder/mod.rs",
                "src/sub/inline/odd.rs",
            ]
        );
    }

    #[test]
    fn a_gate_on_the_file_or_an_outer_module_covers_what_it_declares() {
        let files = [
            (
                "src/lib.rs",
                "mod a; #[cfg(test)] mod t { mod inner; } mod c;",
            ),
            ("src/a.rs", "#![cfg(test)] mod deep;"),
            ("src/a/deep.rs", ""),
            ("src/t/inner.rs", ""),
            ("src/c.rs", ""),
        ];
        assert_eq!(dropped(&files), ["src/a/deep.rs", "src/t/inner.rs"]);
    }

    #[test]
    fn only_a_module_without_a_body_needs_a_parse() {
        for source in [
            "mod a;",
            "pub mod\n  a ;",
            "mod a {} mod b;",
            "mod/* why */ a;",
            "include!(\"a.rs\");",
            "#[x] mod r#type;",
        ] {
            assert!(may_declare(source), "{source}");
        }
        for source in ["", "mod tests { fn f() {} }", "fn modify() { x; }", "mod"] {
            assert!(!may_declare(source), "{source}");
        }
    }

    #[test]
    fn dots_are_resolved_as_the_walk_spells_paths() {
        for (path, plain) in [
            ("src/a/../b.rs", "src/b.rs"),
            ("src/./b.rs", "src/b.rs"),
            ("./src/../b.rs", "./b.rs"),
            ("../src/b.rs", "../src/b.rs"),
            ("../../b.rs", "../../b.rs"),
        ] {
            assert_eq!(without_dots(Path::new(path)), Path::new(plain), "{path}");
        }
    }
}
