//! A project snapshot. Files own symbols. Edges point from callers to dependencies.
use crate::{
    provider::{Engine, Vector},
    store::hash,
};
use anyhow::{Context, Result, ensure};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use regex::Regex;
use rustix::fs::{CWD, Dir, Mode, OFlags, openat};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::File,
    io::Read,
    path::Path,
    sync::LazyLock,
};
use syn::visit::{self, Visit};

type Names = BTreeSet<String>;
#[derive(Clone, Serialize, Deserialize, Default)]
pub struct Source {
    digest: String,
    symbols: Names,
    calls: Names,
    imports: Names,
    vector: Vector,
}
#[derive(Clone, Serialize, Deserialize, Default)]
pub struct Graph {
    pub version: String,
    pub files: BTreeMap<String, Source>,
    symbols: BTreeMap<String, Names>,
    reverse: BTreeMap<String, Names>,
    pub edges: BTreeSet<(String, String, String, String)>,
    pub reused: usize,
    pub skipped: usize,
    pub removed: usize,
}
#[derive(Default)]
struct Tree {
    symbols: Names,
    calls: Names,
    imports: Names,
}
fn use_path(path: &syn::UseTree, prefix: &str, out: &mut Names) {
    use syn::UseTree::*;
    match path {
        Path(p) => use_path(&p.tree, &format!("{prefix}{}::", p.ident), out),
        Group(g) => {
            for item in &g.items {
                use_path(item, prefix, out)
            }
        }
        Name(n) => {
            out.insert(format!("{prefix}{}", n.ident));
        }
        Rename(n) => {
            out.insert(format!("{prefix}{}", n.ident));
        }
        Glob(_) => {
            out.insert(prefix.trim_end_matches("::").into());
        }
    }
}
impl<'a> Visit<'a> for Tree {
    fn visit_item_fn(&mut self, i: &'a syn::ItemFn) {
        self.symbols.insert(i.sig.ident.to_string());
        visit::visit_item_fn(self, i);
    }
    fn visit_impl_item_fn(&mut self, i: &'a syn::ImplItemFn) {
        self.symbols.insert(i.sig.ident.to_string());
        visit::visit_impl_item_fn(self, i);
    }
    fn visit_item_struct(&mut self, i: &'a syn::ItemStruct) {
        self.symbols.insert(i.ident.to_string());
    }
    fn visit_item_enum(&mut self, i: &'a syn::ItemEnum) {
        self.symbols.insert(i.ident.to_string());
    }
    fn visit_item_trait(&mut self, i: &'a syn::ItemTrait) {
        self.symbols.insert(i.ident.to_string());
    }
    fn visit_item_const(&mut self, i: &'a syn::ItemConst) {
        self.symbols.insert(i.ident.to_string());
        visit::visit_item_const(self, i);
    }
    fn visit_item_use(&mut self, i: &'a syn::ItemUse) {
        use_path(&i.tree, "", &mut self.imports);
    }
    fn visit_expr_call(&mut self, i: &'a syn::ExprCall) {
        if let syn::Expr::Path(p) = i.func.as_ref() {
            self.calls.insert(
                p.path
                    .segments
                    .iter()
                    .map(|s| s.ident.to_string())
                    .collect::<Vec<_>>()
                    .join("::"),
            );
        }
        visit::visit_expr_call(self, i);
    }
    fn visit_expr_method_call(&mut self, i: &'a syn::ExprMethodCall) {
        self.calls.insert(i.method.to_string());
        visit::visit_expr_method_call(self, i);
    }
}
static DEF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:fn|def|func|function|class|type|interface|struct|enum|trait|const|let)\s+([A-Za-z_]\w*)").unwrap()
});
static CALL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b([A-Za-z_]\w*)\s*\(").unwrap());
static IMPORT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?m)\b(?:from|import|require)\s*\(?['" ]*([\w./-]+)"#).unwrap());
pub(crate) static SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)-----BEGIN [^\n]*PRIVATE KEY|\b(?:AKIA[A-Z0-9]{16}|gh[pousr]_[A-Za-z0-9]{20,}|sk-[A-Za-z0-9_-]{16,}|sb_[a-f0-9]{64})|(?:secret|token|password|passwd|api[_-]?key|private[_-]?key)["']?\s*[:=]\s*["'][^"'\n]{4,}|://[^/\s:]+:[^/\s]+@"#).unwrap()
});
fn parse(path: &str, body: &str) -> Tree {
    let mut t = Tree::default();
    if path.ends_with(".rs")
        && let Ok(ast) = syn::parse_file(body)
    {
        t.visit_file(&ast);
        return t;
    }
    for c in DEF.captures_iter(body) {
        t.symbols.insert(c[1].into());
    }
    for c in CALL.captures_iter(body) {
        t.calls.insert(c[1].into());
    }
    for c in IMPORT.captures_iter(body) {
        t.imports.insert(c[1].into());
    }
    t
}

const MAX: u64 = 256 * 1024;
fn excluded(name: &str) -> bool {
    let s = name.to_ascii_lowercase();
    s.starts_with('.')
        || matches!(
            s.as_str(),
            "target"
                | "node_modules"
                | "vendor"
                | "dist"
                | "build"
                | "coverage"
                | "__pycache__"
                | "venv"
                | "run"
        )
        || [
            "secret",
            "credential",
            "password",
            "passwd",
            "private_key",
            "api_key",
            "apikey",
            "id_rsa",
            "token.",
            "config.local",
            "keyring",
        ]
        .iter()
        .any(|k| s.contains(k))
}
fn open(dir: &File, name: &str, directory: bool) -> Result<File> {
    let mut flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    if directory {
        flags |= OFlags::DIRECTORY;
    }
    Ok(openat(dir, name, flags, Mode::empty())?.into())
}
pub fn root(path: &Path) -> Result<File> {
    ensure!(
        path.is_absolute() && path.parent().is_some(),
        "select an absolute repository directory"
    );
    let fd = rustix::fs::openat2(
        CWD,
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY,
        Mode::empty(),
        rustix::fs::ResolveFlags::NO_SYMLINKS,
    )?;
    Ok(fd.into())
}
fn read(dir: &File, name: &str) -> Result<Option<String>> {
    let f = open(dir, name, false)?;
    let meta = f.metadata()?;
    use std::os::unix::fs::MetadataExt;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() > MAX {
        return Ok(None);
    }
    let mut bytes = vec![];
    f.take(MAX + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX as usize || bytes.contains(&0) {
        return Ok(None);
    }
    Ok(String::from_utf8(bytes).ok())
}
struct Scan<'a> {
    prev: &'a Graph,
    graph: Graph,
    pending: Vec<(String, String)>,
    seen: usize,
    bytes: usize,
}
impl Scan<'_> {
    fn walk(&mut self, dir: &File, rel: &Path, rules: &mut Vec<Gitignore>) -> Result<()> {
        ensure!(rel.components().count() < 48, "repository nesting limit");
        let depth = rules.len();
        let mut entries = Dir::read_from(dir)?.collect::<rustix::io::Result<Vec<_>>>()?;
        entries.sort_by(|a, b| a.file_name().cmp(b.file_name()));
        for config in [".gitignore", ".ignore"] {
            if entries
                .iter()
                .any(|e| e.file_name().to_bytes() == config.as_bytes())
            {
                let body = read(dir, config)?.context("invalid ignore file")?;
                let mut builder = GitignoreBuilder::new(rel);
                for line in body.lines() {
                    builder.add_line(None, line)?;
                }
                rules.push(builder.build()?);
            }
        }
        for e in entries {
            self.seen += 1;
            ensure!(self.seen <= 100_000, "repository entry limit");
            let Ok(name) = e.file_name().to_str() else {
                continue;
            };
            if name == "." || name == ".." {
                continue;
            }
            let path = rel.join(name);
            let folder = e.file_type() == rustix::fs::FileType::Directory;
            if excluded(name)
                || rules
                    .iter()
                    .rev()
                    .map(|g| g.matched(&path, folder))
                    .find(|m| !m.is_none())
                    .is_some_and(|m| m.is_ignore())
            {
                self.graph.skipped += 1;
                continue;
            }
            if folder {
                self.walk(&open(dir, name, true)?, &path, rules)?;
                continue;
            }
            if e.file_type() != rustix::fs::FileType::RegularFile
                || !matches!(
                    path.extension().and_then(|x| x.to_str()),
                    Some(
                        "rs" | "ts"
                            | "tsx"
                            | "js"
                            | "jsx"
                            | "py"
                            | "go"
                            | "java"
                            | "c"
                            | "cpp"
                            | "h"
                    )
                )
            {
                self.graph.skipped += 1;
                continue;
            }
            let Some(body) = read(dir, name)? else {
                self.graph.skipped += 1;
                continue;
            };
            if SECRET.is_match(&body) {
                self.graph.skipped += 1;
                continue;
            }
            self.bytes += body.len();
            ensure!(
                self.graph.files.len() < 5000 && self.bytes <= 64 * 1024 * 1024,
                "repository size limit"
            );
            let path = path.to_string_lossy().to_string();
            let digest = hash(&body);
            if self.prev.version == self.graph.version
                && let Some(file) = self.prev.files.get(&path)
                && file.digest == digest
            {
                self.graph.files.insert(path, file.clone());
                self.graph.reused += 1;
                continue;
            }
            let Tree {
                symbols,
                calls,
                imports,
            } = parse(&path, &body);
            let descriptor = format!(
                "{} {}",
                path.replace(['/', '.', '_'], " "),
                symbols
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .replace('_', " ")
            );
            self.pending.push((
                path.clone(),
                descriptor[..descriptor.floor_char_boundary(4096.min(descriptor.len()))].into(),
            ));
            self.graph.files.insert(
                path,
                Source {
                    digest,
                    symbols,
                    calls,
                    imports,
                    vector: vec![],
                },
            );
        }
        rules.truncate(depth);
        Ok(())
    }
}
fn stem(p: &str) -> &str {
    Path::new(p)
        .file_stem()
        .and_then(|x| x.to_str())
        .unwrap_or_default()
}
impl Graph {
    pub fn build(dir: &File, prev: &Graph, encoder: &Engine) -> Result<Self> {
        let mut scan = Scan {
            prev,
            graph: Graph {
                version: encoder.cache_id.clone(),
                ..Default::default()
            },
            pending: vec![],
            seen: 0,
            bytes: 0,
        };
        scan.walk(dir, Path::new(""), &mut vec![])?;
        let mut g = scan.graph;
        for chunk in scan.pending.chunks(16) {
            let vectors = encoder.encode(
                &chunk
                    .iter()
                    .map(|(_, text)| text.clone())
                    .collect::<Vec<_>>(),
            )?;
            for ((path, _), vector) in chunk.iter().zip(vectors) {
                g.files.get_mut(path).unwrap().vector = vector;
            }
        }
        g.removed = prev
            .files
            .keys()
            .filter(|p| !g.files.contains_key(*p))
            .count();
        let mut modules: BTreeMap<String, Names> = BTreeMap::new();
        for (path, file) in &g.files {
            modules
                .entry(stem(path).to_owned())
                .or_default()
                .insert(path.clone());
            for name in &file.symbols {
                g.symbols
                    .entry(name.clone())
                    .or_default()
                    .insert(path.clone());
            }
        }
        for (path, file) in &g.files {
            for (kind, items) in [("calls", &file.calls), ("imports", &file.imports)] {
                for item in items {
                    let mut parts = item.rsplit([':', '/', '.']).filter(|p| !p.is_empty());
                    let Some(name) = parts.next() else { continue };
                    let module = parts.next();
                    let Some(owners) = g.symbols.get(name).or_else(|| {
                        if kind == "imports" {
                            modules.get(name)
                        } else {
                            None
                        }
                    }) else {
                        continue;
                    };
                    let mut candidates = owners
                        .iter()
                        .filter(|p| module.is_none_or(|m| m == stem(p)) || owners.len() == 1);
                    if let Some(target) = candidates.next()
                        && candidates.next().is_none()
                        && target != path
                    {
                        g.reverse
                            .entry(target.clone())
                            .or_default()
                            .insert(path.clone());
                        g.edges
                            .insert((path.clone(), kind.into(), target.clone(), item.clone()));
                    }
                }
            }
        }
        Ok(g)
    }
    pub fn stats(&self) -> Value {
        json!({"model":self.version,"files":self.files.len(),"symbols":self.symbols.len(),"edges":self.edges.len(),"reused":self.reused,"encoded":self.files.len()-self.reused,"skipped":self.skipped,"removed":self.removed})
    }
    pub fn anchors(&self, text: &str) -> Names {
        let mut out = Names::new();
        for raw in text.split(|c: char| !c.is_alphanumeric() && !"_./-".contains(c)) {
            let name = raw.trim_matches('.').trim_start_matches('/');
            if self.files.contains_key(name) {
                out.insert(name.to_owned());
            } else if let Some(paths) = self.symbols.get(name)
                && paths.len() == 1
            {
                out.extend(paths.iter().cloned());
            }
            if out.len() >= 32 {
                break;
            }
        }
        out
    }
    pub fn impact(&self, text: &str) -> BTreeMap<String, usize> {
        let mut queue: VecDeque<_> = self
            .anchors(text)
            .into_iter()
            .map(|s| (s, 0usize))
            .collect();
        let mut out = BTreeMap::new();
        while let Some((path, hops)) = queue.pop_front() {
            if out.contains_key(&path) {
                continue;
            }
            if hops < 8
                && let Some(files) = self.reverse.get(&path)
            {
                for f in files {
                    queue.push_back((f.clone(), hops + 1));
                }
            }
            out.insert(path, hops);
        }
        out
    }
    pub fn describe(&self, text: &str) -> Value {
        let reached = self.impact(text);
        let edges = self
            .edges
            .iter()
            .filter(|e| reached.contains_key(&e.2))
            .take(250)
            .collect::<Vec<_>>();
        let symbols = reached
            .keys()
            .take(100)
            .map(|p| (p, &self.files[p].symbols))
            .collect::<BTreeMap<_, _>>();
        json!({"distance":reached,"edges":edges,"symbols":symbols})
    }
    pub fn vectors<'a>(&'a self, anchors: &'a Names) -> impl Iterator<Item = &'a [f32]> {
        anchors
            .iter()
            .filter_map(|p| self.files.get(p).map(|f| f.vector.as_slice()))
    }
}
