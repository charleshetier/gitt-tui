//! Demander une proposition à un modèle pour régler un conflit. Le modèle lit le
//! dépôt par les outils de [`tools`], puis rend sa proposition en appelant
//! `propose` : le tour est fini quand il le fait.
//!
//! L'appel vit dans un fil à part, et l'écran avance par [`Ask::poll`] : la
//! fusion reste utilisable pendant que le modèle travaille, et une proposition
//! n'est jamais qu'une proposition — c'est le lecteur qui l'accepte.

pub mod brief;
pub mod client;
pub mod tools;

#[cfg(test)]
mod tests;

use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Instant;

use serde_json::Value;

use crate::ai::brief::Conflict;
use crate::ai::client::{Call, Model, Said, Turn};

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

/// Ce que le fil de travail a à dire.
enum Step {
    /// Un outil vient d'être appelé : de quoi montrer ce qui se passe.
    Doing(String),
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
        let ask = Ask { model: model.label(), blocks, shown: doing.clone(), doing, since: Instant::now(), beat: 0, from };
        let say = to.clone();
        std::thread::spawn(move || {
            let answer = work(&model, &conflict, note.as_deref(), &say);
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
            shown: String::new(),
            since: Instant::now(),
            beat: 0,
            from,
        }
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

/// La conversation, du dossier aux propositions.
fn work(model: &Model, conflict: &Conflict, note: Option<&str>, say: &Sender<Step>) -> Result<Vec<Proposal>, String> {
    let offers = tools::offers();
    let system = brief::system();
    let mut talk = Talk::new(conflict, model, note);
    // Chaque bloc de plus donne droit à deux allers-retours de plus.
    let rounds = (ROUNDS + 2 * conflict.blocks.len().saturating_sub(1)).min(MAX_ROUNDS);
    for _ in 0..rounds {
        let said = client::send(model, &system, &talk.turns, &offers)?;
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

/// Un échange en cours avec le modèle : ce qui s'est dit, ce qu'il a regardé,
/// et ce qu'il a proposé pour chaque bloc.
struct Talk<'a> {
    conflict: &'a Conflict,
    model: &'a Model,
    turns: Vec<Turn>,
    looked: Vec<String>,
    found: Vec<Option<Proposal>>,
    nudged: bool,
}

impl<'a> Talk<'a> {
    fn new(conflict: &'a Conflict, model: &'a Model, note: Option<&str>) -> Talk<'a> {
        let mut brief = conflict.brief();
        if let Some(note) = note.map(str::trim).filter(|note| !note.is_empty()) {
            brief.push_str(&format!("\nThe reader adds: {note}\n"));
        }
        Talk { conflict, model, turns: vec![Turn::Ask(brief)], looked: Vec::new(), found: vec![None; conflict.blocks.len()], nudged: false }
    }

    /// Prend une réponse du modèle : fait ce qu'il demande, range ce qu'il
    /// propose. Vrai quand l'échange est fini.
    fn hear(&mut self, said: Said, say: &Sender<Step>) -> Result<bool, String> {
        let Said { text, calls } = said;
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
            self.turns.push(Turn::Model { text, calls: Vec::new() });
            self.turns.push(Turn::Ask(match self.found.len() {
                1 => "Call propose with the lines that resolve the block.".to_string(),
                _ => format!("Call propose for each block still to resolve: {}.", self.left()),
            }));
            return Ok(false);
        }
        self.turns.push(Turn::Model { text, calls: calls.clone() });
        for call in &calls {
            let answer = match call.name == tools::PROPOSE {
                true => self.keep(call),
                false => {
                    let what = doing(call);
                    let _ = say.send(Step::Doing(what.clone()));
                    self.looked.push(what);
                    tools::run(&self.conflict.root, &call.name, &call.args)
                }
            };
            self.turns.push(Turn::Result { id: call.id.clone(), text: answer });
        }
        Ok(self.found.iter().all(Option::is_some))
    }

    /// Range une proposition à la place de son bloc, et dit au modèle ce qu'il
    /// reste. Une proposition mal faite lui revient en clair : il se reprend.
    fn keep(&mut self, call: &Call) -> String {
        let total = self.found.len();
        // Sans numéro, c'est le premier bloc qui attend encore.
        let at = match call.args.get("block").and_then(Value::as_u64) {
            Some(number) if (1..=total as u64).contains(&number) => number as usize - 1,
            Some(number) => return format!("there is no block {number}: the blocks are numbered 1 to {total}"),
            None => self.found.iter().position(Option::is_none).unwrap_or(0),
        };
        match proposal(call, self.model, self.looked.clone()) {
            Err(why) => why,
            Ok(mut made) => {
                made.block = at;
                self.found[at] = Some(made);
                match self.found.iter().all(Option::is_some) {
                    true => "Noted. Every block has its proposal.".to_string(),
                    false => format!("Noted. Still to resolve: {}.", self.left()),
                }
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
        ideas,
        model: model.label(),
        looked,
    })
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
