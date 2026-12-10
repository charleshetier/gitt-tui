//! Ce qu'on dit au modèle : sa mission, et le conflit tel qu'on le voit. Le
//! dossier est volontairement court — le bloc, son contexte, et les commits des
//! deux côtés ; le modèle va chercher le reste lui-même avec les outils.

use std::path::{Path, PathBuf};

use crate::kit::config;
use crate::kit::git::output;

/// Lignes du résultat données autour du bloc.
const CONTEXT: usize = 24;

/// Commits donnés d'emblée pour chaque côté.
const COMMITS: usize = 12;

/// Le conflit à régler, tel que `gitmerge` le voit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Conflict {
    pub root: PathBuf,
    pub repo: String,
    pub path: String,
    /// `merge`, `rebase`… et le nom de ce qui arrive.
    pub operation: String,
    pub ours: String,
    pub theirs: String,
    /// Les blocs à régler, tous du même fichier. Posés ensemble, ils se règlent
    /// mieux que l'un après l'autre : deux conflits d'un fichier ont le plus
    /// souvent la même cause, et ce que le modèle apprend du premier sert au second.
    pub blocks: Vec<Block>,
}

/// Un bloc en conflit, dans ses trois versions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Block {
    /// Numéro de la première ligne du bloc dans le résultat.
    pub line: usize,
    pub base: Vec<String>,
    pub ours: Vec<String>,
    pub theirs: Vec<String>,
    /// Le résultat juste avant et juste après le bloc.
    pub before: Vec<String>,
    pub after: Vec<String>,
}

/// Sa mission, la même à chaque fois. Ce qui dépend du conflit est dans le
/// dossier, pas ici : un fournisseur peut mettre cette consigne en cache.
pub fn system() -> String {
    let mut text = MISSION.to_string();
    // `instructions` de la configuration, dans le format d'opencode : des
    // fichiers, dont le contenu s'ajoute à la consigne. C'est là qu'on demande
    // une explication en français, ou les usages de la maison.
    for path in &config::config().instructions {
        match read(path) {
            Some(added) => text.push_str(&format!("\n\n{}", added.trim())),
            None => text.push_str(&format!("\n\n(the instructions of {path} could not be read)")),
        }
    }
    text
}

/// Un fichier d'instructions : sous le dossier de configuration, ou absolu,
/// `~` compris.
fn read(path: &str) -> Option<String> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let full = match path.strip_prefix("~/") {
        Some(rest) => PathBuf::from(home?).join(rest),
        None => match Path::new(path).is_absolute() {
            true => PathBuf::from(path),
            false => config::dir()?.join(path),
        },
    };
    std::fs::read_to_string(full).ok()
}

const MISSION: &str = "\
You resolve one git merge conflict, and nothing else.

The block comes in three versions: BASE, the common ancestor; OURS, the side \
already in place; THEIRS, the side coming in. Write the lines that keep what \
both sides meant.

Work like a reviewer who has to answer for the result:
- Read what each side did against BASE, and why it did it. git_log and \
git_show give you the intent behind a change; a one-line diff rarely does.
- Never drop one side's intent to make the merge simple. A side that renamed, \
moved or rewrote code still means it: follow it with grep and git_diff, and \
apply the other side's change where the code lives now.
- Keep the file's own habits: indentation, quotes, naming, the language of its \
comments and strings.
- Suspect the easy answer. If both sides touched the same line for different \
reasons, the resolution is usually both intents, not one of them.

Then call propose, once:
- lines: the block, and only the block. No merge markers, no surrounding \
context, no commentary between the lines. An empty array means the block is \
removed.
- why: what each side wanted, and how these lines keep both. A few sentences, \
no padding.
- elsewhere: when the code one side changed now lives in another file — the \
other side moved or extracted it — the block alone cannot keep both intents: \
it keeps the call, and the change belongs where the code went. Give that \
change: the path, old (the lines to replace, copied exactly from read_file \
without the line numbers, enough of them to be found only once) and new (what \
replaces them). One entry per place. Only what this conflict requires: no \
tidying, no other fix.
- notes: what the reader must check that you could not, with its file and \
line. A change you can write goes in elsewhere, not here.
- alternatives: the other defensible resolutions, when the choice depends on \
something only the reader knows.

When several blocks are given, they belong to one file and usually share a \
cause: a rename, a changed signature, a moved function. Look once, then call \
propose once per block, with its number in block. Resolve them consistently: \
what you decide for one must hold for the others.

You read the repository and nothing else: there is no tool that writes. The \
reader accepts or refuses your lines, and each change elsewhere, themselves.";

impl Conflict {
    /// Le dossier du conflit, tel que le modèle le reçoit.
    pub fn brief(&self) -> String {
        let mut text = String::new();
        let operation = match self.operation.is_empty() {
            true => format!("Conflicts on {}, with no operation in progress.", self.ours),
            false => format!("{} of {} into {}.", self.operation, self.theirs, self.ours),
        };
        text.push_str(&format!("Repository: {}\n{operation}\n", self.repo));
        let facts = facts(&self.root, &self.operation);
        // Un côté nommé par son commit le dit déjà : `9b8619e (main)`.
        let side = |name: &str, commit: &str| match name.starts_with(commit) {
            true => name.to_string(),
            false => format!("{name} ({commit})"),
        };
        text.push_str(&format!(
            "OURS is {}, THEIRS is {}, BASE is their common ancestor ({}).\n",
            side(&self.ours, &facts.ours),
            side(&self.theirs, &facts.theirs),
            facts.base
        ));
        text.push_str(&format!(
            "The three versions of the whole file are the git stages: git_show :1:{} for BASE, :2: for OURS, :3: for THEIRS.\n",
            self.path
        ));
        // Un seul bloc se dit sans numéro ; plusieurs se numérotent, et c'est
        // ce numéro que `propose` reprend.
        match self.blocks.as_slice() {
            [only] => text.push_str(&format!("\nFile: {}, block at line {}.\n", self.path, only.line)),
            many => text.push_str(&format!(
                "\nFile: {}, {} blocks to resolve. Call propose once for each, with its number.\n",
                self.path,
                many.len()
            )),
        }
        let version = |name: &str, lines: &[String]| match lines.is_empty() {
            true => format!("\n--- {name} (nothing)\n"),
            false => format!("\n--- {name} ({} lines)\n{}\n", lines.len(), lines.join("\n")),
        };
        for (at, block) in self.blocks.iter().enumerate() {
            if self.blocks.len() > 1 {
                text.push_str(&format!("\n=== Block {}, at line {}\n", at + 1, block.line));
            }
            text.push_str(&version("BASE", &block.base));
            text.push_str(&version("OURS", &block.ours));
            text.push_str(&version("THEIRS", &block.theirs));
            if !block.before.is_empty() {
                text.push_str(&format!("\n--- the lines just above the block\n{}\n", block.before.join("\n")));
            }
            if !block.after.is_empty() {
                text.push_str(&format!("\n--- the lines just below the block\n{}\n", block.after.join("\n")));
            }
        }
        if self.blocks.len() > 1 {
            text.push_str("\n=== For the whole file\n");
        }
        // Les commits de chaque côté sur ce fichier : l'intention, en une ligne.
        for (name, range) in [("our side", &facts.our_range), ("the incoming side", &facts.their_range)] {
            let Some(range) = range else { continue };
            let log = log(&self.root, range, &self.path);
            if !log.is_empty() {
                text.push_str(&format!("\n--- commits of {name} on this file ({range})\n{log}\n"));
            }
        }
        text
    }
}

/// Les révisions du conflit, telles que les outils les acceptent.
struct Facts {
    ours: String,
    theirs: String,
    base: String,
    our_range: Option<String>,
    their_range: Option<String>,
}

fn facts(root: &Path, operation: &str) -> Facts {
    let short = |rev: &str| output(root, &["rev-parse", "--short", rev]).map(|hex| hex.trim().to_string()).ok();
    let head = match operation {
        "merge" => "MERGE_HEAD",
        "rebase" => "REBASE_HEAD",
        "cherry-pick" => "CHERRY_PICK_HEAD",
        "revert" => "REVERT_HEAD",
        _ => "",
    };
    let ours = short("HEAD").unwrap_or_else(|| "HEAD".to_string());
    let theirs = short(head).unwrap_or_default();
    let base = match theirs.is_empty() {
        true => String::new(),
        false => output(root, &["merge-base", "HEAD", &theirs]).map(|hex| hex.trim()[..12.min(hex.trim().len())].to_string()).unwrap_or_default(),
    };
    let range = |from: &str, to: &str| (!from.is_empty() && !to.is_empty()).then(|| format!("{from}..{to}"));
    Facts {
        our_range: range(&base, &ours),
        their_range: range(&base, &theirs),
        theirs: match theirs.is_empty() {
            true => "not a revision here".to_string(),
            false => theirs.clone(),
        },
        base: match base.is_empty() {
            true => "unknown".to_string(),
            false => base.clone(),
        },
        ours,
    }
}

fn log(root: &Path, range: &str, path: &str) -> String {
    let limit = COMMITS.to_string();
    let call = ["log", "--no-decorate", "--date=short", "--format=%h %ad %an %s", "-n", &limit, range, "--", path];
    output(root, &call).map(|text| text.trim_end().to_string()).unwrap_or_default()
}

/// Le contexte d'un bloc : ce qu'on donne au-dessus et au-dessous.
pub fn around(lines: &[String], from: usize, to: usize) -> (Vec<String>, Vec<String>) {
    let before = lines[from.saturating_sub(CONTEXT)..from].to_vec();
    let after = lines[to.min(lines.len())..(to + CONTEXT).min(lines.len())].to_vec();
    (before, after)
}
