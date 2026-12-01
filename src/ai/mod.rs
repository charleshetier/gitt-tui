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

/// Allers-retours accordés au modèle avant qu'on renonce.
const ROUNDS: usize = 8;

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
    Done(Result<Proposal, String>),
}

/// Une demande en cours. L'écran la garde, l'interroge à chaque tour de boucle,
/// et la laisse tomber si l'utilisateur renonce.
pub struct Ask {
    from: Receiver<Step>,
    /// Modèle interrogé, pour le dire à l'écran.
    pub model: String,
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
        let ask = Ask { model: model.label(), shown: doing.clone(), doing, since: Instant::now(), beat: 0, from };
        let say = to.clone();
        std::thread::spawn(move || {
            let answer = work(&model, &conflict, note.as_deref(), &say);
            // L'écran a pu renoncer : son absence n'est pas une erreur.
            let _ = to.send(Step::Done(answer));
        });
        Ok(ask)
    }

    /// Avance la demande sans attendre : la proposition quand elle est là.
    pub fn poll(&mut self) -> Option<Result<Proposal, String>> {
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

/// La conversation, du dossier à la proposition.
fn work(model: &Model, conflict: &Conflict, note: Option<&str>, say: &Sender<Step>) -> Result<Proposal, String> {
    let offers = tools::offers();
    let system = brief::system();
    let mut brief = conflict.brief();
    if let Some(note) = note.map(str::trim).filter(|note| !note.is_empty()) {
        brief.push_str(&format!("\nThe reader adds: {note}\n"));
    }
    let mut turns = vec![Turn::Ask(brief)];
    let mut looked: Vec<String> = Vec::new();
    let mut nudged = false;
    for _ in 0..ROUNDS {
        let said = client::send(model, &system, &turns, &offers)?;
        if let Some(call) = said.calls.iter().find(|call| call.name == tools::PROPOSE) {
            return proposal(call, model, looked);
        }
        // Rien à faire : on le lui redemande une fois, puis on renonce.
        if said.calls.is_empty() {
            if nudged {
                return Err(match said.text.trim().is_empty() {
                    true => "the model proposed nothing".to_string(),
                    false => said.text.trim().chars().take(300).collect(),
                });
            }
            nudged = true;
            turns.push(Turn::Model { text: said.text, calls: Vec::new() });
            turns.push(Turn::Ask("Call propose with the lines that resolve the block.".to_string()));
            continue;
        }
        let Said { text, calls } = said;
        turns.push(Turn::Model { text, calls: calls.clone() });
        for call in &calls {
            let what = doing(call);
            let _ = say.send(Step::Doing(what.clone()));
            looked.push(what);
            turns.push(Turn::Result { id: call.id.clone(), text: tools::run(&conflict.root, &call.name, &call.args) });
        }
    }
    Err(format!("the model kept looking after {ROUNDS} rounds, without proposing anything"))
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
        return Err("the model called propose without any line".to_string());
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
