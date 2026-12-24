//! Finds the messages in the sources: every `tr!`, `trn!` and `msg!`, wherever it stands.
//!
//! The sources are read as Rust tokens rather than as a syntax tree, because the arguments of
//! other macros (`format!`, `matches!`) are only tokens in one. Comments and strings can't be
//! mistaken for a call this way either.

use std::{
    collections::{HashMap, hash_map},
    fs, io,
    path::{Path, PathBuf},
};

use ferrune_l10n::po::Entry;
use proc_macro2::{TokenStream, TokenTree};
use syn::{
    LitStr, Token,
    parse::{ParseStream, Parser},
};

mod keyword {
    syn::custom_keyword!(ctx);
}

/// A call of one of the macros.
struct Call {
    context: Option<LitStr>,
    text: LitStr,
    plural: Option<LitStr>,
}

/// The messages of every crate below the workspace `root`, in the order of the files and of
/// their places there.
pub fn extract(root: &Path) -> Result<Vec<Entry>, String> {
    let mut files = Vec::new();
    for package in list(&root.join("crates"))? {
        // The tool's own sources only have messages about messages.
        if package.file_name().is_some_and(|name| name != "ferrune-l10n-tool") {
            sources(&package.join("src"), &mut files)?;
        }
    }
    let mut messages = Messages::default();
    for path in files {
        let name = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
        let source = fs::read_to_string(&path).map_err(|err| format!("{name}: {err}"))?;
        let tokens: TokenStream = source.parse().map_err(|err| format!("{name}: {err}"))?;
        messages.find(tokens, &name)?;
    }
    Ok(messages.entries)
}

/// The Rust files below `folder`, sorted.
fn sources(folder: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    for path in list(folder)? {
        if path.is_dir() {
            sources(&path, out)?;
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

/// What `folder` contains, sorted; nothing if there is no such folder.
fn list(folder: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = match fs::read_dir(folder) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries.and_then(|entries| entries.map(|entry| Ok(entry?.path())).collect::<io::Result<Vec<_>>>()),
    };
    let mut paths = entries.map_err(|err| format!("{}: {err}", folder.display()))?;
    paths.sort();
    Ok(paths)
}

#[derive(Default)]
struct Messages {
    entries: Vec<Entry>,
    /// Each message's place in `entries`, by context and text.
    places: HashMap<(Option<String>, String), usize>,
}

impl Messages {
    fn find(&mut self, tokens: TokenStream, file: &str) -> Result<(), String> {
        let tokens: Vec<TokenTree> = tokens.into_iter().collect();
        for (at, token) in tokens.iter().enumerate() {
            let TokenTree::Group(group) = token else { continue };
            if let Some(name) = macro_name(&tokens[..at]).filter(|name| ["tr", "trn", "msg"].contains(&name.as_str())) {
                let parser = |input: ParseStream<'_>| call(input, name == "trn");
                let call = parser.parse2(group.stream()).map_err(|err| {
                    format!("{file}:{}: {name}! needs its text as string literals: {err}", group.span_open().start().line)
                })?;
                self.add(call, file)?;
            }
            // Calls can be nested, as in the value of a placeholder.
            self.find(group.stream(), file)?;
        }
        Ok(())
    }

    fn add(&mut self, call: Call, file: &str) -> Result<(), String> {
        let line = call.text.span().start().line;
        let (context, id) = (call.context.map(|context| context.value()), call.text.value());
        let plural = call.plural.map(|plural| plural.value());
        match self.places.entry((context, id)) {
            hash_map::Entry::Occupied(place) => {
                let entry = &mut self.entries[*place.get()];
                if entry.plural != plural {
                    let elsewhere = entry.references.join(", ");
                    return Err(format!(
                        "{file}:{line}: {:?} has another plural in {elsewhere}, or none; give one of them a `ctx:`",
                        entry.id
                    ));
                }
                if entry.references.iter().all(|known| known != file) {
                    entry.references.push(file.to_owned());
                }
            }
            hash_map::Entry::Vacant(place) => {
                let (context, id) = place.key().clone();
                place.insert(self.entries.len());
                let text = vec![String::new(); if plural.is_some() { 2 } else { 1 }];
                self.entries.push(Entry { references: vec![file.to_owned()], context, id, plural, text, ..Entry::default() });
            }
        }
        Ok(())
    }
}

/// The name of the macro whose arguments come after `before`.
fn macro_name(before: &[TokenTree]) -> Option<String> {
    match before {
        [.., TokenTree::Ident(name), TokenTree::Punct(bang)] if bang.as_char() == '!' => Some(name.to_string()),
        _ => None,
    }
}

fn call(input: ParseStream<'_>, counted: bool) -> syn::Result<Call> {
    let mut context = None;
    if input.peek(keyword::ctx) {
        input.parse::<keyword::ctx>()?;
        input.parse::<Token![:]>()?;
        context = Some(input.parse()?);
        input.parse::<Token![,]>()?;
    }
    let text = input.parse()?;
    let mut plural = None;
    if counted {
        input.parse::<Token![,]>()?;
        plural = Some(input.parse()?);
    }
    // The count and the values.
    input.parse::<TokenStream>()?;
    Ok(Call { context, text, plural })
}
