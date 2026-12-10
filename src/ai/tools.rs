//! Ce que le modèle peut regarder dans le dépôt : l'historique, une version d'un
//! fichier, un fichier de travail, et une recherche. Tout est en lecture seule,
//! tout reste sous la racine du dépôt, et chaque réponse est tronquée : le
//! modèle doit pouvoir chercher où le code est passé, rien de plus.

use std::path::Path;

use serde_json::{Value, json};

use crate::ai::client::Offer;
use crate::kit::git;

/// Caractères rendus par un outil, au plus.
const ROOM: usize = 6000;

/// Lignes rendues par un outil, au plus.
const LINES: usize = 200;

/// Nom de l'outil par lequel le modèle rend sa proposition.
pub const PROPOSE: &str = "propose";

/// Les outils offerts au modèle. `propose` est le dernier mot : l'appeler clôt
/// l'échange.
pub fn offers() -> Vec<Offer> {
    let string = |about: &str| json!({ "type": "string", "description": about });
    vec![
        Offer {
            name: "git_log",
            about: "Commits, most recent first. Use it to learn why each side changed the code.",
            params: json!({
                "type": "object",
                "properties": {
                    "range": string("revision range, such as BASE..OURS; omit for the current branch"),
                    "path": string("limit to this file or folder"),
                    "limit": { "type": "integer", "description": "how many commits, 20 by default" },
                },
            }),
        },
        Offer {
            name: "git_show",
            about: "A file as it was at a revision, or a commit with its diff when path is omitted.",
            params: json!({
                "type": "object",
                "properties": { "rev": string("revision, such as BASE, OURS, THEIRS or a hash"), "path": string("file path") },
                "required": ["rev"],
            }),
        },
        Offer {
            name: "git_diff",
            about: "What changed between two revisions. Use it to see a whole side's change, renames included.",
            params: json!({
                "type": "object",
                "properties": { "from": string("revision"), "to": string("revision"), "path": string("limit to this file or folder") },
                "required": ["from", "to"],
            }),
        },
        Offer {
            name: "read_file",
            about: "A file of the working tree, with its line numbers. The conflicted file holds the merge markers.",
            params: json!({
                "type": "object",
                "properties": {
                    "path": string("path from the root of the repository"),
                    "from": { "type": "integer", "description": "first line, 1 by default" },
                    "to": { "type": "integer", "description": "last line" },
                },
                "required": ["path"],
            }),
        },
        Offer {
            name: "grep",
            about: "Where a text appears in the repository. Use it when code may have moved to another file.",
            params: json!({
                "type": "object",
                "properties": { "pattern": string("text or regular expression"), "path": string("limit to this file or folder") },
                "required": ["pattern"],
            }),
        },
        Offer {
            name: PROPOSE,
            about: "Your answer for one block: the lines that resolve it, and why. Call it once per block.",
            params: json!({
                "type": "object",
                "properties": {
                    "block": { "type": "integer", "description": "the number of the block these lines resolve, when several were given" },
                    "lines": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "the resolved block, line by line, with no merge marker and no surrounding context",
                    },
                    "why": string("why these lines keep what both sides meant, in a few sentences"),
                    "confidence": { "type": "string", "enum": ["high", "medium", "low"] },
                    "notes": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "what the reader should check elsewhere, such as code that moved to another file",
                    },
                    "elsewhere": {
                        "type": "array",
                        "description": "changes this resolution needs in OTHER files, when the code a side changed now lives there. The reader reviews each one as a diff, and accepts or refuses it",
                        "items": {
                            "type": "object",
                            "properties": {
                                "path": string("the file to change, from the root of the repository; never the conflicted file itself"),
                                "old": {
                                    "type": "array",
                                    "items": { "type": "string" },
                                    "description": "the lines to replace, copied exactly from read_file without the line numbers; enough of them to be found only once",
                                },
                                "new": { "type": "array", "items": { "type": "string" }, "description": "the lines that replace them; empty to remove them" },
                                "why": string("what this change carries over, in a sentence"),
                            },
                            "required": ["path", "old", "new"],
                        },
                    },
                    "alternatives": {
                        "type": "array",
                        "description": "other defensible resolutions, in order of preference",
                        "items": {
                            "type": "object",
                            "properties": { "label": string("a few words"), "lines": { "type": "array", "items": { "type": "string" } }, "why": string("what it assumes") },
                            "required": ["label", "lines"],
                        },
                    },
                },
                "required": ["lines", "why"],
            }),
        },
    ]
}

/// Fait ce que le modèle demande, et rend ce qu'il doit lire. Une erreur est une
/// réponse comme une autre : le modèle la lit et se reprend.
pub fn run(root: &Path, name: &str, args: &Value) -> String {
    let text = |key: &str| args.get(key).and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty());
    let number = |key: &str| args.get(key).and_then(Value::as_u64).map(|value| value as usize);
    let answer = match name {
        "git_log" => {
            let limit = number("limit").unwrap_or(20).clamp(1, 100).to_string();
            let mut call: Vec<&str> = vec!["log", "--no-decorate", "--date=short", "--format=%h %ad %an %s", "-n", &limit];
            if let Some(range) = text("range") {
                call.push(range);
            }
            let path = text("path");
            if let Some(path) = path {
                call.extend(["--", path]);
            }
            git(root, &call)
        }
        "git_show" => {
            let Some(rev) = text("rev") else { return "rev is needed".to_string() };
            match text("path") {
                Some(path) => git(root, &["show", &format!("{rev}:{path}")]),
                None => git(root, &["show", "--stat", "--format=%h %an %ad%n%s%n%n%b", rev]),
            }
        }
        "git_diff" => {
            let (Some(from), Some(to)) = (text("from"), text("to")) else { return "from and to are needed".to_string() };
            let mut call = vec!["diff", "--find-renames", from, to];
            if let Some(path) = text("path") {
                call.extend(["--", path]);
            }
            git(root, &call)
        }
        "read_file" => {
            let Some(path) = text("path") else { return "path is needed".to_string() };
            read(root, path, number("from"), number("to"))
        }
        "grep" => {
            let Some(pattern) = text("pattern") else { return "pattern is needed".to_string() };
            let mut call = vec!["grep", "--line-number", "--no-color", "-I", "-e", pattern];
            if let Some(path) = text("path") {
                call.extend(["--", path]);
            }
            git(root, &call)
        }
        other => return format!("there is no tool called {other}"),
    };
    crop(&answer)
}

/// Un appel à git, dont l'échec se lit comme le reste.
fn git(root: &Path, args: &[&str]) -> String {
    let done = git::git(root).args(args).output();
    match done {
        Err(why) => format!("git could not be run: {why}"),
        Ok(done) => {
            let out = String::from_utf8_lossy(&done.stdout).trim_end().to_string();
            match out.is_empty() {
                false => out,
                true => {
                    let said = String::from_utf8_lossy(&done.stderr).trim().to_string();
                    match said.is_empty() {
                        true => "nothing".to_string(),
                        false => said,
                    }
                }
            }
        }
    }
}

/// Un fichier du dossier de travail, numéroté. Le chemin reste sous la racine :
/// rien d'absolu, aucun `..`.
fn read(root: &Path, path: &str, from: Option<usize>, to: Option<usize>) -> String {
    let relative = Path::new(path);
    if relative.is_absolute() || relative.components().any(|part| part.as_os_str() == "..") {
        return "the path must stay inside the repository".to_string();
    }
    let Ok(text) = std::fs::read_to_string(root.join(relative)) else {
        return format!("{path} cannot be read; grep or git_show may find it elsewhere");
    };
    let from = from.unwrap_or(1).max(1);
    let to = to.unwrap_or(usize::MAX);
    let numbered: Vec<String> = text
        .lines()
        .enumerate()
        .map(|(at, line)| (at + 1, line))
        .filter(|(number, _)| *number >= from && *number <= to)
        .map(|(number, line)| format!("{number}\t{line}"))
        .collect();
    match numbered.is_empty() {
        true => format!("{path} has no line in that range"),
        false => numbered.join("\n"),
    }
}

/// Coupe ce qui est trop long, en le disant : le modèle peut demander la suite.
fn crop(text: &str) -> String {
    let lines: Vec<&str> = text.lines().take(LINES + 1).collect();
    let mut out = lines[..lines.len().min(LINES)].join("\n");
    let cut = lines.len() > LINES;
    let long = out.chars().count() > ROOM;
    if long {
        out = out.chars().take(ROOM).collect();
    }
    match cut || long {
        true => format!("{out}\n… cut here; ask for a narrower range to see the rest"),
        false => out,
    }
}
