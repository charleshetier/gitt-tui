//! Demander une proposition à un modèle pour régler un conflit. Le modèle lit le
//! dépôt par les outils de [`tools`], puis rend sa proposition en appelant
//! `propose` : le tour est fini quand il le fait.
//!
//! L'appel vit dans un fil à part, et l'écran avance par [`Ask::poll`] : la
//! fusion reste utilisable pendant que le modèle travaille, et une proposition
//! n'est jamais qu'une proposition — c'est le lecteur qui l'accepte.

pub mod brief;
pub mod client;
pub mod stream;
pub mod tools;

#[cfg(test)]
mod tests;

use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Instant;

use serde_json::Value;

use crate::ai::brief::Conflict;
use crate::ai::client::{Call, Cancel, Model, Said, Stop, Turn};
use crate::ai::stream::Piece;
use crate::kit::git::{inside, output};

/// Allers-retours accordés au modèle avant qu'on renonce, pour un bloc ; et
/// le plafond, quel que soit leur nombre.
const ROUNDS: usize = 8;
const MAX_ROUNDS: usize = 20;

/// Durée d'une image du sablier, en millisecondes.
const FRAME: u64 = 120;

/// Une autre résolution défendable, quand le choix revient au lecteur.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Idea {
    pub label: String,
    pub lines: Vec<String>,
    pub why: String,
}

/// Une modification que la résolution demande dans un autre fichier : le code
/// qu'un côté a changé vit maintenant là. Ce n'est qu'une proposition de plus,
/// que le lecteur examine et garde ou refuse — rien ne s'écrit sans lui.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Elsewhere {
    /// Le fichier, depuis la racine du dépôt.
    pub path: String,
    /// Les lignes à remplacer, telles qu'elles sont dans le fichier.
    pub old: Vec<String>,
    /// Celles qui les remplacent ; aucune, elles s'en vont.
    pub new: Vec<String>,
    pub why: String,
}

impl Elsewhere {
    /// Où sont les lignes à remplacer dans un texte : le rang de la première,
    /// si elles y sont une fois et une seule ; sinon, combien de fois elles y
    /// sont. Les blancs de fin de ligne ne comptent pas : un modèle les perd.
    pub fn find<T: AsRef<str>>(&self, lines: &[T]) -> Result<usize, usize> {
        let same = |at: usize| self.old.iter().zip(&lines[at..]).all(|(old, line)| old.trim_end() == line.as_ref().trim_end());
        let found: Vec<usize> = match self.old.len() {
            0 => Vec::new(),
            len => (0..(lines.len() + 1).saturating_sub(len)).filter(|at| same(*at)).collect(),
        };
        match found.as_slice() {
            [only] => Ok(*only),
            many => Err(many.len()),
        }
    }

    /// Ce qu'elle change, en deux nombres : lignes ajoutées, lignes retirées.
    pub fn size(&self) -> (usize, usize) {
        (self.new.len(), self.old.len())
    }
}

/// Ce que le modèle propose : les lignes du bloc, et de quoi en juger.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Proposal {
    /// Rang du bloc qu'elle règle, parmi ceux de la demande.
    pub block: usize,
    pub lines: Vec<String>,
    pub why: String,
    /// `high`, `medium`, `low`, tel que le modèle le dit ; vide s'il se tait.
    pub confidence: String,
    /// Ce qu'il faut vérifier ailleurs : du code qui a changé de fichier, par exemple.
    pub notes: Vec<String>,
    /// Ce qu'il faut changer ailleurs pour que ces lignes tiennent.
    pub elsewhere: Vec<Elsewhere>,
    pub ideas: Vec<Idea>,
    /// Qui l'a faite, et ce qu'il a fallu pour l'avoir.
    pub model: String,
    pub looked: Vec<String>,
}

impl Proposal {
    /// Les lignes de la proposition retenue : la sienne, ou une autre idée.
    pub fn lines(&self, idea: Option<usize>) -> &[String] {
        match idea.and_then(|at| self.ideas.get(at)) {
            Some(idea) => &idea.lines,
            None => &self.lines,
        }
    }

    /// Ce qui la justifie, pour l'idée retenue.
    pub fn why(&self, idea: Option<usize>) -> &str {
        match idea.and_then(|at| self.ideas.get(at)) {
            Some(idea) if !idea.why.is_empty() => &idea.why,
            _ => &self.why,
        }
    }
}

/// Une ligne du journal d'une demande : ce que le modèle s'est dit, ce qu'il a
/// fait, ce que cela a coûté, et pourquoi cela s'est arrêté. C'est de quoi ne
/// plus attendre à l'aveugle, et comprendre une demande qui tourne court.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// Un aller-retour commence.
    Round(usize),
    /// Ce que le modèle se dit, à mesure qu'il le pense.
    Thinking(String),
    /// Ce qu'il dit tout haut.
    Said(String),
    /// Un outil appelé, et ce qu'il a rendu, en bref.
    Tool { what: String, got: String },
    /// Une proposition rangée — ou renvoyée, et pourquoi.
    Proposed(String),
    /// Ce que nous lui avons répondu pour le relancer.
    Nudged(String),
    /// Ce que l'aller-retour a coûté, et comment il s'est fini.
    Spent { input: u64, output: u64, stop: String },
    /// La fin de la demande, et sa raison.
    Ended(String),
}

/// Le journal d'une demande, qui lui survit : on le relit après coup.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Journal {
    pub model: String,
    pub entries: Vec<Entry>,
}

impl Journal {
    /// Ajoute une ligne. Ce qui se pense et ce qui se dit arrive par morceaux,
    /// qui se recollent.
    pub fn push(&mut self, entry: Entry) {
        match (self.entries.last_mut(), entry) {
            (Some(Entry::Thinking(text)), Entry::Thinking(more)) | (Some(Entry::Said(text)), Entry::Said(more)) => text.push_str(&more),
            (_, entry) => self.entries.push(entry),
        }
    }
}

/// Ce que le fil de travail a à dire.
pub(crate) enum Step {
    /// Ce que le modèle est en train de faire, en deux mots, pour la ligne d'état.
    Doing(String),
    /// Une ligne de plus au journal.
    Log(Entry),
    Done(Result<Vec<Proposal>, String>),
}

/// Une demande en cours. L'écran la garde, l'interroge à chaque tour de boucle,
/// et la laisse tomber si l'utilisateur renonce.
pub struct Ask {
    from: Receiver<Step>,
    /// Modèle interrogé, pour le dire à l'écran.
    pub model: String,
    /// Nombre de blocs posés dans la demande.
    pub blocks: usize,
    /// Ce qu'il est en train de faire.
    pub doing: String,
    /// Tout ce qui s'est passé depuis le début, à lire pendant ou après.
    pub journal: Journal,
    /// De quoi arrêter l'appel en cours quand on y renonce.
    cancel: Cancel,
    pub since: Instant,
    /// Ce qui a été affiché en dernier : la seconde, et ce qu'il faisait.
    beat: u64,
    shown: String,
}

impl Ask {
    /// Lance la demande. L'erreur arrive tout de suite quand il n'y a pas de
    /// modèle configuré : rien n'est lancé pour rien.
    pub fn new(conflict: Conflict, note: Option<String>) -> Result<Ask, String> {
        let model = Model::from_config()?;
        let (to, from) = mpsc::channel();
        let doing = "reading the conflict".to_string();
        let blocks = conflict.blocks.len();
        let journal = Journal { model: model.label(), entries: Vec::new() };
        let cancel = Cancel::default();
        let ask = Ask {
            model: model.label(),
            blocks,
            shown: doing.clone(),
            doing,
            journal,
            cancel: cancel.clone(),
            since: Instant::now(),
            beat: 0,
            from,
        };
        let say = to.clone();
        std::thread::spawn(move || {
            let answer = work(&model, &conflict, note.as_deref(), &say, &cancel);
            // La fin se lit dans le journal, qu'elle soit bonne ou non.
            let _ = say.send(Step::Log(Entry::Ended(match &answer {
                Ok(made) if made.len() == conflict.blocks.len() => format!("{} proposed", count(made.len(), "block")),
                Ok(made) => format!("{} of {} proposed", made.len(), count(conflict.blocks.len(), "block")),
                Err(why) => why.clone(),
            })));
            // L'écran a pu renoncer : son absence n'est pas une erreur.
            let _ = to.send(Step::Done(answer));
        });
        Ok(ask)
    }

    /// Avance la demande sans attendre : les propositions quand elles sont là,
    /// une par bloc réglé — il peut en manquer si le modèle s'est arrêté en route.
    pub fn poll(&mut self) -> Option<Result<Vec<Proposal>, String>> {
        loop {
            match self.from.try_recv() {
                Ok(Step::Doing(what)) => self.doing = what,
                Ok(Step::Log(entry)) => self.journal.push(entry),
                Ok(Step::Done(answer)) => return Some(answer),
                Err(mpsc::TryRecvError::Empty) => return None,
                // Le fil est mort sans rien dire : ce n'est pas normal, mais ce
                // n'est pas une raison de laisser l'écran attendre pour toujours.
                Err(mpsc::TryRecvError::Disconnected) => return Some(Err("the model was not reached".to_string())),
            }
        }
    }

    /// Temps écoulé, en secondes.
    pub fn waited(&self) -> u64 {
        self.since.elapsed().as_secs()
    }

    /// Une demande qui n'aboutira pas, pour éprouver l'attente sans modèle.
    #[cfg(test)]
    pub fn waiting() -> Ask {
        let (to, from) = mpsc::channel();
        // L'émetteur doit survivre, sinon la demande se dirait rompue.
        std::mem::forget(to);
        Ask {
            model: "lmstudio/petit".to_string(),
            blocks: 1,
            doing: "reading the conflict".to_string(),
            journal: Journal { model: "lmstudio/petit".to_string(), entries: Vec::new() },
            cancel: Cancel::default(),
            shown: String::new(),
            since: Instant::now(),
            beat: 0,
            from,
        }
    }

    /// Une demande dont le test tient l'autre bout : il y dit ce que le
    /// modèle aurait dit.
    #[cfg(test)]
    pub(crate) fn fed() -> (Ask, Sender<Step>) {
        let (to, from) = mpsc::channel();
        let mut ask = Ask::waiting();
        ask.from = from;
        (ask, to)
    }

    /// Le journal, quand la demande est finie : il lui survit.
    pub fn into_journal(mut self) -> Journal {
        std::mem::take(&mut self.journal)
    }

    /// Image du sablier, qui tourne tant que le modèle travaille.
    pub fn frame(&self) -> usize {
        (self.since.elapsed().as_millis() / FRAME as u128) as usize
    }

    /// Vrai quand ce qui s'affiche a changé : le sablier qui tourne, ou l'outil
    /// en cours. Sans cela l'écran se redessinerait soixante fois par seconde
    /// pour ne rien changer.
    pub fn moved(&mut self) -> bool {
        let now = self.frame() as u64;
        let moved = now != self.beat || self.doing != self.shown;
        self.beat = now;
        self.shown = self.doing.clone();
        moved
    }
}

/// Laisser tomber une demande l'arrête : le processus qui porte l'appel est
/// tué, et le serveur cesse d'écrire pour personne.
impl Drop for Ask {
    fn drop(&mut self) {
        self.cancel.stop();
    }
}

/// « 1 block », « 3 blocks ».
fn count(number: usize, what: &str) -> String {
    match number {
        1 => format!("1 {what}"),
        _ => format!("{number} {what}s"),
    }
}

/// La conversation, du dossier aux propositions.
fn work(model: &Model, conflict: &Conflict, note: Option<&str>, say: &Sender<Step>, cancel: &Cancel) -> Result<Vec<Proposal>, String> {
    let offers = tools::offers();
    let system = brief::system();
    let mut talk = Talk::new(conflict, model, note);
    // Chaque bloc de plus donne droit à deux allers-retours de plus.
    let rounds = (ROUNDS + 2 * conflict.blocks.len().saturating_sub(1)).min(MAX_ROUNDS);
    for round in 1..=rounds {
        let _ = say.send(Step::Log(Entry::Round(round)));
        let _ = say.send(Step::Doing("waiting for the model".to_string()));
        // Ce qu'il pense et ce qu'il écrit part au journal à mesure, et la
        // ligne d'état dit lequel des deux il fait.
        let mut state = "";
        let mut hear = |piece: Piece| {
            let (now, entry) = match piece {
                Piece::Thinking(text) => ("thinking", Entry::Thinking(text.to_string())),
                Piece::Text(text) => ("answering", Entry::Said(text.to_string())),
            };
            if state != now {
                state = now;
                let _ = say.send(Step::Doing(now.to_string()));
            }
            let _ = say.send(Step::Log(entry));
        };
        let said = client::send(model, &system, &talk.turns, &offers, cancel, &mut hear)?;
        let _ = say.send(Step::Log(Entry::Spent { input: said.usage.input, output: said.usage.output, stop: said.stop.told().to_string() }));
        // Coupé par la limite de jetons avant d'avoir rien demandé : le
        // relancer referait le même chemin vers le même mur.
        if said.stop == Stop::Length && said.calls.is_empty() {
            return match talk.found.iter().any(Option::is_some) {
                true => Ok(talk.proposals()),
                false => Err(cut_short(&said)),
            };
        }
        if talk.hear(said, say)? {
            return Ok(talk.proposals());
        }
    }
    // Ce qui est réglé reste bon à prendre, même si tout ne l'est pas.
    match talk.found.iter().any(Option::is_some) {
        true => Ok(talk.proposals()),
        false => Err(format!("the model kept looking after {rounds} rounds, without proposing anything")),
    }
}

/// Pourquoi une réponse coupée par la limite de jetons n'a rien donné, et quoi
/// y faire : c'est le cas d'un modèle qui pense plus long que ce qu'on lui laisse.
fn cut_short(said: &Said) -> String {
    let spent = match said.usage.output {
        0 => String::new(),
        output => format!(" after {output} tokens"),
    };
    let on = match said.text.trim().is_empty() && !said.thinking.is_empty() {
        true => ", all of them spent thinking",
        false => "",
    };
    format!("the answer was cut at the token limit{spent}{on}: raise limit.output, or make the model think less")
}

/// Un échange en cours avec le modèle : ce qui s'est dit, ce qu'il a regardé,
/// et ce qu'il a proposé pour chaque bloc.
struct Talk<'a> {
    conflict: &'a Conflict,
    model: &'a Model,
    turns: Vec<Turn>,
    looked: Vec<String>,
    found: Vec<Option<Proposal>>,
    /// Les blocs dont une proposition est déjà repartie pour ce qu'elle
    /// demandait ailleurs : on ne la renvoie pas deux fois.
    bounced: Vec<bool>,
    nudged: bool,
}

impl<'a> Talk<'a> {
    fn new(conflict: &'a Conflict, model: &'a Model, note: Option<&str>) -> Talk<'a> {
        let mut brief = conflict.brief();
        if let Some(note) = note.map(str::trim).filter(|note| !note.is_empty()) {
            brief.push_str(&format!("\nThe reader adds: {note}\n"));
        }
        Talk { conflict, model, turns: vec![Turn::Ask(brief)], looked: Vec::new(), found: vec![None; conflict.blocks.len()], bounced: vec![false; conflict.blocks.len()], nudged: false }
    }

    /// Prend une réponse du modèle : fait ce qu'il demande, range ce qu'il
    /// propose. Vrai quand l'échange est fini.
    fn hear(&mut self, said: Said, say: &Sender<Step>) -> Result<bool, String> {
        let Said { text, calls, thinking, .. } = said;
        // Rien à faire : on le lui redemande une fois, puis on s'en tient à ce
        // qu'on a — et s'il n'y a rien, on renonce.
        if calls.is_empty() {
            if self.nudged {
                return match (self.found.iter().any(Option::is_some), text.trim().is_empty()) {
                    (true, _) => Ok(true),
                    (false, true) => Err("the model proposed nothing".to_string()),
                    (false, false) => Err(text.trim().chars().take(300).collect()),
                };
            }
            self.nudged = true;
            self.turns.push(Turn::Model { text, calls: Vec::new(), thinking });
            let nudge = match self.found.len() {
                1 => "Call propose with the lines that resolve the block.".to_string(),
                _ => format!("Call propose for each block still to resolve: {}.", self.left()),
            };
            let _ = say.send(Step::Log(Entry::Nudged(nudge.clone())));
            self.turns.push(Turn::Ask(nudge));
            return Ok(false);
        }
        self.turns.push(Turn::Model { text, calls: calls.clone(), thinking });
        for call in &calls {
            let answer = match call.name == tools::PROPOSE {
                true => {
                    let (answer, noted) = self.keep(call);
                    let _ = say.send(Step::Log(Entry::Proposed(noted)));
                    answer
                }
                false => {
                    let what = doing(call);
                    let _ = say.send(Step::Doing(what.clone()));
                    self.looked.push(what.clone());
                    let answer = tools::run(&self.conflict.root, &call.name, &call.args);
                    let _ = say.send(Step::Log(Entry::Tool { what, got: gist(&answer) }));
                    answer
                }
            };
            self.turns.push(Turn::Result { id: call.id.clone(), text: answer });
        }
        Ok(self.found.iter().all(Option::is_some))
    }

    /// Range une proposition à la place de son bloc. Rend ce qu'on en dit au
    /// modèle — ce qu'il reste, ou ce qui cloche, pour qu'il se reprenne — et
    /// ce qu'on en note au journal.
    fn keep(&mut self, call: &Call) -> (String, String) {
        let total = self.found.len();
        // Sans numéro, c'est le premier bloc qui attend encore.
        let at = match call.args.get("block").and_then(Value::as_u64) {
            Some(number) if (1..=total as u64).contains(&number) => number as usize - 1,
            Some(number) => {
                let why = format!("there is no block {number}: the blocks are numbered 1 to {total}");
                return (why.clone(), format!("sent back: {why}"));
            }
            None => self.found.iter().position(Option::is_none).unwrap_or(0),
        };
        match proposal(call, self.model, self.looked.clone()) {
            Err(why) => (why.clone(), format!("sent back: {why}")),
            Ok(mut made) => {
                // Ce qu'elle demande ailleurs doit tenir. Sinon elle repart, une
                // fois : le modèle se reprend le plus souvent. S'il n'y arrive
                // pas, le bloc vaut mieux que rien, et ce qui n'a pas tenu se
                // dit avec ce qu'il reste à vérifier.
                let (holds, wrong) = elsewhere(&call.args, self.conflict);
                if !wrong.is_empty() && !std::mem::replace(&mut self.bounced[at], true) {
                    let why = format!("{}. Fix it and call propose again for this block; a change you cannot write goes in notes instead", wrong.join("; "));
                    return (why.clone(), format!("sent back: {why}"));
                }
                made.elsewhere = holds;
                made.notes.extend(wrong.into_iter().map(|why| format!("A change the model wanted elsewhere did not hold — {why}")));
                made.block = at;
                let mut noted = format!("block {}: {} proposed", at + 1, count(made.lines.len(), "line"));
                if !made.elsewhere.is_empty() {
                    let paths: Vec<&str> = made.elsewhere.iter().map(|edit| edit.path.as_str()).collect();
                    noted.push_str(&format!(", with {} elsewhere ({})", count(paths.len(), "change"), paths.join(", ")));
                }
                self.found[at] = Some(made);
                let answer = match self.found.iter().all(Option::is_some) {
                    true => "Noted. Every block has its proposal.".to_string(),
                    false => format!("Noted. Still to resolve: {}.", self.left()),
                };
                (answer, noted)
            }
        }
    }

    /// Les blocs sans proposition, dits par leurs numéros.
    fn left(&self) -> String {
        let numbers: Vec<String> =
            self.found.iter().enumerate().filter(|(_, found)| found.is_none()).map(|(at, _)| format!("block {}", at + 1)).collect();
        numbers.join(", ")
    }

    /// Les propositions obtenues, dans l'ordre des blocs.
    fn proposals(self) -> Vec<Proposal> {
        self.found.into_iter().flatten().collect()
    }
}

/// Ce qu'un outil a rendu, en une ligne : son début, et ce qu'il reste.
fn gist(answer: &str) -> String {
    let mut lines = answer.lines();
    let first: String = lines.next().unwrap_or_default().chars().take(90).collect();
    match lines.count() {
        0 => first,
        more => format!("{first}  (+{})", count(more, "line")),
    }
}

/// Ce qu'un appel d'outil fait, en quelques mots.
fn doing(call: &Call) -> String {
    let first = ["range", "rev", "from", "pattern", "path"].iter().find_map(|key| call.args.get(key).and_then(Value::as_str));
    match first {
        Some(what) => format!("{} {}", call.name, what),
        None => call.name.clone(),
    }
}

/// Lit la proposition dans l'appel de `propose`.
fn proposal(call: &Call, model: &Model, looked: Vec<String>) -> Result<Proposal, String> {
    let args = &call.args;
    let Some(lines) = text_lines(args.get("lines")) else {
        return Err("propose was called without lines: give them as an array of strings, empty if the block goes away".to_string());
    };
    let ideas = args
        .get("alternatives")
        .and_then(Value::as_array)
        .map(|ideas| {
            ideas
                .iter()
                .filter_map(|idea| {
                    let lines = text_lines(idea.get("lines"))?;
                    let label = string(idea.get("label"));
                    Some(Idea { label: if label.is_empty() { "another idea".to_string() } else { label }, lines, why: string(idea.get("why")) })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Proposal {
        block: 0,
        lines,
        why: string(args.get("why")),
        confidence: string(args.get("confidence")),
        notes: args
            .get("notes")
            .and_then(Value::as_array)
            .map(|notes| notes.iter().map(|note| string(Some(note))).filter(|note| !note.is_empty()).collect())
            .unwrap_or_default(),
        // Lues à part : il faut le dépôt pour savoir si elles tiennent.
        elsewhere: Vec::new(),
        ideas,
        model: model.label(),
        looked,
    })
}

/// Lit les modifications demandées ailleurs, et vérifie que chacune tient : un
/// fichier du dépôt, qui n'est pas celui du conflit ni en conflit lui-même, et
/// des lignes à remplacer qui s'y trouvent une fois et une seule. Rend celles
/// qui tiennent, et pour les autres ce qui cloche, dans les mots que le modèle
/// lira pour se reprendre : on ne laisse pas au lecteur une modification qu'on
/// ne saurait pas placer.
pub(crate) fn elsewhere(args: &Value, conflict: &Conflict) -> (Vec<Elsewhere>, Vec<String>) {
    let (mut made, mut wrong): (Vec<Elsewhere>, Vec<String>) = (Vec::new(), Vec::new());
    let Some(entries) = args.get("elsewhere").and_then(Value::as_array) else { return (made, wrong) };
    for (at, entry) in entries.iter().enumerate() {
        let path = string(entry.get("path"));
        match checked(entry, &path, conflict) {
            // Ce qui ne change rien, ou ce qui est dit deux fois, ne se propose pas.
            Ok(edit) if edit.old == edit.new || made.contains(&edit) => {}
            Ok(edit) => made.push(edit),
            Err(why) => wrong.push(format!("elsewhere {}, {}: {why}", at + 1, if path.is_empty() { "no path" } else { &path })),
        }
    }
    (made, wrong)
}

/// Une modification demandée ailleurs, si elle tient ; sinon, pourquoi.
fn checked(entry: &Value, path: &str, conflict: &Conflict) -> Result<Elsewhere, String> {
    if path.is_empty() {
        return Err("give the path of the file to change".to_string());
    }
    if !inside(path) {
        return Err("the path must stay inside the repository".to_string());
    }
    if path == conflict.path {
        return Err("this is the conflicted file: what it needs goes in the lines of its blocks".to_string());
    }
    let (Some(old), Some(new)) = (plain_lines(entry.get("old")), plain_lines(entry.get("new"))) else {
        return Err("give old and new as arrays of lines; new is empty to remove the lines".to_string());
    };
    if old.is_empty() {
        return Err("old is empty: give the lines to replace, or the line the new ones go next to".to_string());
    }
    let edit = Elsewhere { path: path.to_string(), old, new, why: string(entry.get("why")) };
    if edit.old == edit.new {
        return Ok(edit);
    }
    if output(&conflict.root, &["ls-files", "-u", "--", path]).is_ok_and(|unmerged| !unmerged.trim().is_empty()) {
        return Err("this file is in conflict itself: it is resolved in its own blocks".to_string());
    }
    let Ok(text) = std::fs::read_to_string(conflict.root.join(path)) else {
        return Err("the file cannot be read: give its path from the root of the repository, as grep shows it".to_string());
    };
    let lines: Vec<&str> = text.lines().collect();
    match edit.find(&lines) {
        Ok(_) => Ok(edit),
        Err(0) => Err("the lines of old are not in the file as given: copy them from read_file, without the line numbers".to_string()),
        Err(times) => Err(format!("the lines of old appear {times} times in the file: add a line of context around them, in old and in new")),
    }
}

/// Des lignes telles que le modèle les rend, sans rien en jeter : celles d'un
/// autre fichier, où une ligne de signes égal n'est pas un marqueur de conflit.
fn plain_lines(value: Option<&Value>) -> Option<Vec<String>> {
    match value? {
        Value::Array(lines) => Some(lines.iter().filter_map(Value::as_str).flat_map(|line| line.split('\n')).map(|line| line.trim_end_matches('\r').to_string()).collect()),
        Value::String(text) if text.is_empty() => Some(Vec::new()),
        Value::String(text) => Some(text.split('\n').map(|line| line.trim_end_matches('\r').to_string()).collect()),
        _ => None,
    }
}

fn string(value: Option<&Value>) -> String {
    value.and_then(Value::as_str).unwrap_or_default().trim().to_string()
}

/// Les lignes d'un bloc telles que le modèle les rend. Un modèle écrit parfois
/// tout dans une seule chaîne, et laisse parfois traîner un marqueur de conflit :
/// on redécoupe, et on jette les marqueurs.
fn text_lines(value: Option<&Value>) -> Option<Vec<String>> {
    let lines: Vec<String> = match value? {
        Value::Array(lines) => lines.iter().filter_map(Value::as_str).flat_map(|line| line.split('\n')).map(str::to_string).collect(),
        Value::String(text) => text.split('\n').map(str::to_string).collect(),
        _ => return None,
    };
    let marker = |line: &String| {
        let start = line.trim_start();
        ["<<<<<<<", "=======", ">>>>>>>", "|||||||"].iter().any(|mark| start.starts_with(mark))
    };
    Some(lines.into_iter().filter(|line| !marker(line)).collect())
}
