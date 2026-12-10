//! État de `gitmerge` : les fichiers en conflit, celui qu'on règle, le curseur
//! dans son résultat, et ce que chaque action y change.

use std::ops::Range;

use anyhow::Result;
use ratatui::crossterm::event::KeyEvent;
use ratatui::layout::{Position, Rect};

use crate::ai::brief::{self, Block, Conflict};
use crate::ai::{self, Ask, Elsewhere, Journal, Proposal};
use crate::kit::edit::{self, Edit, Entry, Keys, Mode};
use crate::kit::find::Needle;
use crate::kit::git::Repo;
use crate::kit::history::{self, History, Outcome};
use crate::kit::notice::{Clipboard, Copied, Flash};
use crate::kit::syntax::Tinter;
use crate::merge::git::{self, Incoming, Unmerged, Versions};
use crate::merge::model::{Doc, Kind, Pos, Segment, Side, Snapshot, State};

/// Rangées gardées au-dessus de l'endroit où l'on saute : un peu de contexte.
const JUMP_MARGIN: usize = 4;

/// Rangées gardées entre le curseur et le bord de la vue.
pub const SCROLL_MARGIN: usize = 2;

/// Nombre de pas qu'on peut défaire.
const MAX_UNDO: usize = 500;

/// Occurrence d'une recherche : la ligne du résultat, puis le rang et la
/// longueur dans le texte affiché.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    pub line: usize,
    pub start: usize,
    pub len: usize,
}

#[derive(Clone, Debug)]
pub struct Find {
    pub query: String,
    /// Occurrences, dans l'ordre de lecture.
    pub hits: Vec<Hit>,
    /// Occurrence où l'on se trouve, parmi `hits`.
    pub current: Option<usize>,
}

impl Find {
    /// Occurrences d'une ligne du résultat : début, longueur, et si c'est
    /// l'occurrence courante.
    pub fn on(&self, line: usize) -> impl Iterator<Item = (usize, usize, bool)> + '_ {
        let first = self.hits.partition_point(|hit| hit.line < line);
        self.hits[first..]
            .iter()
            .enumerate()
            .take_while(move |(_, hit)| hit.line == line)
            .map(move |(i, hit)| (hit.start, hit.len, self.current == Some(first + i)))
    }
}

/// Le résultat et le curseur tels qu'ils étaient avant une modification.
struct Step {
    segs: Snapshot,
    row: usize,
    col: usize,
}

/// Un fichier en cours de fusion : son document, le curseur et la vue.
pub struct Sheet {
    pub doc: Doc,
    /// Rangée du curseur dans le document, et colonne dans la ligne du résultat.
    pub row: usize,
    pub col: usize,
    /// Rang, dans le texte affiché, que le curseur cherche à garder d'une ligne à l'autre.
    want: usize,
    /// Première rangée affichée, et défilement de côté.
    pub top: usize,
    pub x: usize,
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// Le résultat a changé depuis sa dernière écriture.
    pub dirty: bool,
    /// Le résultat a été écrit dans le fichier.
    pub saved: bool,
    /// Le fichier a été remis à git comme réglé.
    pub staged: bool,
    /// Le fichier de travail avait déjà été retouché à la main.
    pub edited: bool,
    /// Fichiers où une proposition gardée ici demandait une modification qu'on
    /// a refusée : le résultat ne tient peut-être pas sans elle, et `S` le
    /// rappelle une fois avant de remettre le fichier à git.
    pub owed: Vec<String>,
    /// Teintes des trois colonnes : la nôtre, le résultat, celle qui arrive.
    pub tints: [Tinter; 3],
    pub find: Option<Find>,
}

impl Sheet {
    fn new(versions: &Versions, path: &str, syntax: bool, beside: bool) -> Sheet {
        let doc = match beside {
            true => Doc::beside(&versions.ours, &versions.theirs),
            false => {
                let mut doc = Doc::new(&versions.base, &versions.ours, &versions.theirs);
                doc.crlf |= versions.crlf;
                doc
            }
        };
        let tinter = || Tinter::new(syntax.then_some(path));
        // Le curseur va au premier conflit, ou au premier changement. Un fichier
        // ouvert à côté s'ouvre en haut : on y vient chercher un endroit qu'on
        // a en tête, pas ce que la fusion y a changé.
        let first = doc.segs.iter().position(|seg| seg.pending()).or_else(|| doc.segs.iter().position(|seg| seg.kind != Kind::Equal));
        let row = first.filter(|_| !beside).map_or(0, |seg| doc.seg_row(seg));
        Sheet {
            doc,
            row,
            col: 0,
            want: 0,
            top: row.saturating_sub(JUMP_MARGIN),
            x: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            dirty: false,
            saved: false,
            staged: false,
            edited: versions.edited,
            owed: Vec::new(),
            tints: [tinter(), tinter(), tinter()],
            find: None,
        }
    }

    pub fn pos(&self) -> Pos {
        self.doc.at_row(self.row)
    }

    /// Ligne du résultat sous le curseur ; aucune sur une rangée vide.
    pub fn line(&self) -> Option<&str> {
        self.doc.line(self.pos())
    }

    /// Ramène le curseur dans le document et dans sa ligne.
    pub fn settle_cursor(&mut self, mode: Mode) {
        self.settle(mode);
    }

    fn settle(&mut self, mode: Mode) {
        self.row = self.row.min(self.doc.rows().saturating_sub(1));
        self.col = self.col.min(edit::last_col(self.line().unwrap_or(""), mode));
    }

    /// Le curseur a bougé dans sa ligne : c'est là qu'il voudra rester.
    fn keep_column(&mut self) {
        self.want = edit::cell(self.line().unwrap_or(""), self.col);
    }

    fn go(&mut self, pos: Pos, col: usize) {
        self.row = self.doc.row_of(pos);
        self.col = col;
        self.keep_column();
    }

    /// Change de rangée en gardant, autant que possible, la même colonne à l'écran.
    fn move_rows(&mut self, delta: isize, mode: Mode) {
        let last = self.doc.rows().saturating_sub(1) as isize;
        self.row = (self.row as isize + delta).clamp(0, last) as usize;
        let line = self.line().unwrap_or("");
        self.col = edit::col_at(line, self.want).min(edit::last_col(line, mode));
    }

    /// Amène la vue sur la rangée du curseur après un saut, avec un peu de contexte au-dessus.
    fn reveal(&mut self, page: usize) {
        let rows = self.doc.segs.get(self.pos().seg).map_or(1, |seg| seg.rows());
        let visible = self.row >= self.top && self.row + rows.min(page) <= self.top + page;
        if !visible {
            self.top = self.row.saturating_sub(JUMP_MARGIN);
        }
    }

    /// Retient l'état présent, pour pouvoir y revenir.
    fn record(&mut self) {
        self.undo.push(Step { segs: self.doc.snapshot(), row: self.row, col: self.col });
        if self.undo.len() > MAX_UNDO {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// Le résultat a changé à partir de la ligne `line`.
    fn changed(&mut self, line: usize) {
        self.dirty = true;
        self.staged = false;
        self.tints[1].invalidate(line);
        if let Some(find) = self.find.take() {
            self.find = Some(Find { hits: self.search(&find.query), query: find.query, current: None });
        }
    }

    fn search(&self, query: &str) -> Vec<Hit> {
        let needle = Needle::new(query);
        let mut hits = Vec::new();
        if needle.is_empty() {
            return hits;
        }
        for (line, text) in self.doc.lines().enumerate() {
            hits.extend(needle.starts(&edit::shown(text)).into_iter().map(|start| Hit { line, start, len: needle.len() }));
        }
        hits
    }

    /// Place du curseur, comme une occurrence : ligne du résultat et rang affiché.
    fn cursor_place(&self) -> (usize, usize) {
        (self.doc.line_number(self.pos()), edit::cell(self.line().unwrap_or(""), self.col))
    }

    /// Met le curseur sur l'occurrence courante.
    fn go_to_hit(&mut self, page: usize) {
        let Some(hit) = self.find.as_ref().and_then(|find| find.hits.get(find.current?)).copied() else { return };
        let pos = self.doc.pos_of_line(hit.line);
        let col = edit::col_at(self.doc.line(pos).unwrap_or(""), hit.start);
        self.go(pos, col);
        self.reveal(page);
    }

    /// Conflits qui attendent encore dans ce fichier.
    pub fn unresolved(&self) -> usize {
        self.doc.unresolved()
    }
}

/// Fichier en conflit, lu quand on y arrive ; ou fichier ouvert à côté.
pub struct File {
    pub entry: Unmerged,
    pub state: FileState,
    /// La fusion ne l'arrête pas : on l'a ouvert à côté des conflits, pour y
    /// reporter ce qu'un conflit demande ailleurs. À gauche la version de
    /// HEAD, au milieu le fichier ; il n'y a pas de colonne de droite.
    pub beside: bool,
}

pub enum FileState {
    Unread,
    Open(Box<Sheet>),
    /// Ne peut pas être fusionné ici : pourquoi.
    Refused(String),
}

impl File {
    pub fn sheet(&self) -> Option<&Sheet> {
        match &self.state {
            FileState::Open(sheet) => Some(sheet),
            _ => None,
        }
    }

    pub fn sheet_mut(&mut self) -> Option<&mut Sheet> {
        match &mut self.state {
            FileState::Open(sheet) => Some(sheet),
            _ => None,
        }
    }

    fn dirty(&self) -> bool {
        self.sheet().is_some_and(|sheet| sheet.dirty)
    }

    pub fn staged(&self) -> bool {
        self.sheet().is_some_and(|sheet| sheet.staged)
    }

    fn conflicted(entry: Unmerged) -> File {
        File { entry, state: FileState::Unread, beside: false }
    }

    fn opened_beside(path: &str) -> File {
        let entry = Unmerged { path: path.to_string(), stages: [None, None, None], regular: true };
        File { entry, state: FileState::Unread, beside: true }
    }

    /// Plus rien n'y attend. Un conflit doit être remis à git ; un fichier
    /// ouvert à côté n'attend que si on l'a retouché, jusqu'à ce qu'il le soit
    /// aussi — sans quoi le commit de la fusion partirait sans lui.
    pub fn settled(&self) -> bool {
        match (self.beside, self.sheet()) {
            (false, _) => self.staged(),
            (true, Some(sheet)) => sheet.staged || !(sheet.dirty || sheet.saved),
            (true, None) => true,
        }
    }
}

/// Fichiers proposés au plus par le choix d'un fichier.
const MAX_FOUND: usize = 60;

/// `f` : le choix d'un fichier du dépôt, à ouvrir à côté des conflits. La
/// saisie du bas tient ce qu'on cherche ; la liste suit à chaque touche.
pub struct Picker {
    all: Vec<String>,
    /// Ceux qui répondent à la saisie, les meilleurs d'abord.
    pub found: Vec<String>,
    /// Celui que `Entrée` ouvrira.
    pub at: usize,
}

impl Picker {
    fn new(all: Vec<String>) -> Picker {
        let mut picker = Picker { all, found: Vec::new(), at: 0 };
        picker.search("");
        picker
    }

    /// Les chemins qui contiennent chaque mot de la saisie, sans égard à la
    /// casse. Ceux dont le nom du fichier y répond passent devant ceux dont
    /// seul un dossier y répond, et les plus courts d'abord.
    fn search(&mut self, query: &str) {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let mut found: Vec<(u8, usize, &String)> = self
            .all
            .iter()
            .filter_map(|path| {
                let low = path.to_lowercase();
                if !words.iter().all(|word| low.contains(word)) {
                    return None;
                }
                let name = low.rsplit('/').next().unwrap_or(&low);
                let rank = match words.is_empty() {
                    true => 0,
                    false if words.iter().all(|word| name.starts_with(word)) => 0,
                    false if words.iter().all(|word| name.contains(word)) => 1,
                    false => 2,
                };
                // Sans saisie, l'ordre des chemins : on parcourt le dépôt.
                Some((rank, if words.is_empty() { 0 } else { path.len() }, path))
            })
            .collect();
        found.sort();
        self.found = found.into_iter().take(MAX_FOUND).map(|(_, _, path)| path.clone()).collect();
        self.at = 0;
    }
}

/// Zones de l'écran, mémorisées au dessin pour traduire les clics.
#[derive(Clone, Default)]
pub struct HitMap {
    pub body: Rect,
    /// Pour chaque ligne du corps : la rangée du document, et le rang de la
    /// ligne d'écran dans une rangée repliée.
    pub lines: Vec<(usize, usize)>,
    /// Colonnes des flèches, à gauche et à droite du résultat.
    pub left_gutter: u16,
    pub right_gutter: u16,
    /// Colonnes du code du résultat : début et fin.
    pub code: (u16, u16),
    pub wrap: bool,
    pub folder: Option<Rect>,
    pub remote: Option<Rect>,
}

/// Question posée avant de perdre des résultats non écrits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confirm {
    Quit,
    Reload,
    /// Remettre à git un résultat dont une modification demandée ailleurs a été refusée.
    Stage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// `q`, `Ctrl+C` : quitter, après confirmation s'il reste des résultats non écrits.
    Quit,
    /// `L` : l'historique du bloc sous le curseur, ou du fichier.
    History,
    /// Le panneau de l'historique est ouvert : les touches, la molette et les
    /// clics sont à lui.
    HistoryKey(KeyEvent),
    HistoryScroll(isize),
    HistoryClick(u16, u16),
    /// `Esc` : fermer l'aide, annuler une question, retirer une recherche.
    Back,
    Help,
    Move(isize),
    Page(isize),
    Top,
    Bottom,
    /// Molette : la vue défile, le curseur suit s'il sort de l'écran.
    Scroll(isize),
    Edit(Edit),
    /// `n` / `N` : conflit suivant ou précédent ; pendant une recherche, occurrence.
    Next(isize),
    /// `Tab` / `Maj+Tab` : fichier suivant ou précédent, en conflit ou ouvert à côté.
    File(isize),
    /// `f` : ouvrir un fichier du dépôt à côté des conflits.
    Open,
    /// Dans une liste où l'on choisit : monter ou descendre.
    PromptMove(isize),
    /// `}` / `{` : changement suivant ou précédent.
    Change(isize),
    /// `>` / `<` : prendre notre côté, ou celui qui arrive.
    Take(Side),
    /// `Espace` : tenir le conflit pour réglé tel qu'il est.
    Dismiss,
    /// `m` / `M` : fusionner mot à mot le conflit sous le curseur, ou tous ceux
    /// du fichier qui s'y prêtent.
    Merge { all: bool },
    Save,
    Stage,
    Reload,
    Wrap,
    /// `v` et `V` : commencer une sélection, par caractères ou par lignes.
    Pick {
        lines: bool,
    },
    /// `Échap` : abandonner la sélection.
    Unpick,
    /// `y` sur une sélection : la copier.
    Yank,
    /// `Ctrl+V` dans une saisie : y coller le presse-papiers.
    PromptPaste,
    /// `d` ou `x` sur une sélection : la couper.
    Cut,
    Find,
    PromptKey(char),
    PromptBackspace,
    PromptSubmit,
    PromptCancel,
    Click(Position),
    /// `Alt+M` : demander au modèle de régler le conflit sous le curseur, ou
    /// ceux de la sélection ; `Alt+Maj+M`, tous ceux du fichier. `Alt+N` fait de
    /// même après une consigne.
    Propose { note: bool, all: bool },
    /// `Alt+R` : ouvrir ou refermer le journal du modèle — ce qu'il se dit, ce
    /// qu'il fait, ce qui l'a arrêté.
    Trace,
    /// Dans le journal : remonter de tant de lignes, ou redescendre.
    TraceScroll(isize),
    /// `n` / `N` pendant l'examen de plusieurs propositions : passer à une autre.
    Judge(isize),
    /// `Alt+Entrée` : garder toutes les propositions encore à juger.
    AcceptAll,
    /// `Entrée` : garder la proposition à l'examen.
    Accept,
    /// `Échap` : refuser la proposition, ou renoncer à la demande en cours.
    Refuse,
    /// `e` : montrer ou cacher les raisons de la proposition.
    Explain,
    /// `Tab` : passer à l'idée suivante de la proposition.
    Idea(isize),
    /// Réponse à la question posée.
    Answer(bool),
    /// Une touche en attend une autre, ou n'a rien fait : seulement redessiner.
    Redraw,
}

/// Ce qu'on attend d'un modèle : la demande, et le bloc qu'elle vise.
pub struct Pending {
    pub ask: Ask,
    /// Fichier et blocs d'alors, dans l'ordre de la demande : le curseur a pu
    /// bouger depuis.
    pub file: usize,
    pub segs: Vec<usize>,
}

/// Le journal du modèle, ouvert à l'écran : où on en est de sa lecture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Trace {
    /// Lignes remontées depuis la fin. À zéro, on suit ce qui s'écrit.
    pub back: usize,
}

/// Blocs qu'une seule demande peut porter. Au-delà, l'attente s'allonge et le
/// modèle perd en précision : mieux vaut deux demandes.
pub const MAX_BLOCKS: usize = 8;

/// Le sort d'une proposition pendant l'examen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Encore à juger : elle est dans le résultat, en violet.
    Open,
    Kept,
    Refused,
}

/// Une proposition, le bloc qu'elle règle, et ce qu'on en a décidé.
pub struct Item {
    pub proposal: Proposal,
    pub seg: usize,
    /// L'idée retenue parmi les autres ; aucune, c'est la proposition de tête.
    pub idea: Option<usize>,
    pub verdict: Verdict,
}

/// Une modification qu'une proposition demande dans un autre fichier, et ce
/// qu'on en a décidé. Elle se juge comme une proposition : elle est dans le
/// résultat de ce fichier, ouvert à côté des conflits, en violet, face aux
/// lignes qu'elle remplace.
pub struct Follow {
    pub edit: Elsewhere,
    /// La proposition qui la demande, parmi celles de l'examen.
    pub from: usize,
    /// Le fichier où elle se fait.
    pub file: usize,
    /// Rang de sa première ligne dans le résultat de ce fichier, avant l'examen.
    line: usize,
    /// Le bloc qu'elle y occupe, tant qu'elle n'est pas refusée.
    pub seg: Option<usize>,
    pub verdict: Verdict,
}

/// Ce qu'on regarde pendant l'examen : la proposition d'un bloc, ou une
/// modification qu'elle demande ailleurs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Block(usize),
    Follow(usize),
}

/// Un fichier d'à côté tel qu'il était avant l'examen : on en repart à chaque
/// fois, et on le rend tel quel si rien n'y est gardé.
struct Before {
    file: usize,
    segs: Snapshot,
    row: usize,
    col: usize,
    dirty: bool,
    staged: bool,
}

/// Des propositions à l'examen, une par bloc, chacune suivie de ce qu'elle
/// demande ailleurs. Elles sont déjà dans le résultat, en violet, mais rien
/// n'est décidé : `Entrée` garde celle qu'on regarde, `Échap` rend à son bloc
/// le résultat d'avant, et l'on passe à la suivante.
pub struct Review {
    pub items: Vec<Item>,
    pub follows: Vec<Follow>,
    /// L'ordre de l'examen : chaque proposition, puis ce qu'elle demande ailleurs.
    order: Vec<Slot>,
    /// Celle qu'on regarde, dans cet ordre.
    pub at: usize,
    pub file: usize,
    /// Le résultat d'avant toute proposition : on en repart à chaque fois.
    before: (Snapshot, usize, usize),
    beside: Vec<Before>,
    /// Les fichiers à partir de ce rang ont été ouverts pour l'examen : ceux
    /// où rien ne reste se referment avec lui.
    opened_from: usize,
    /// Le panneau des raisons est ouvert.
    pub explain: bool,
}

impl Review {
    pub fn slot(&self) -> Slot {
        self.order[self.at]
    }

    /// La proposition qu'on regarde ; devant une modification faite ailleurs,
    /// celle qui la demande.
    pub fn item(&self) -> &Item {
        match self.slot() {
            Slot::Block(at) => &self.items[at],
            Slot::Follow(at) => &self.items[self.follows[at].from],
        }
    }

    /// La modification faite ailleurs qu'on regarde, si c'en est une.
    pub fn follow(&self) -> Option<&Follow> {
        match self.slot() {
            Slot::Follow(at) => self.follows.get(at),
            Slot::Block(_) => None,
        }
    }

    /// Ce que la proposition qu'on regarde demande ailleurs.
    pub fn follows_of_item(&self) -> impl Iterator<Item = &Follow> + '_ {
        let from = match self.slot() {
            Slot::Block(at) => at,
            Slot::Follow(at) => self.follows[at].from,
        };
        self.follows.iter().filter(move |follow| follow.from == from)
    }

    /// Les idées de la proposition qu'on regarde, celle de tête comprise : ce
    /// que `Tab` fait défiler.
    pub fn count(&self) -> usize {
        self.item().proposal.ideas.len() + 1
    }

    /// Rang de l'idée retenue, de 1 à `count`.
    pub fn rank(&self) -> usize {
        self.item().idea.map_or(0, |at| at + 1) + 1
    }

    /// Il y a plus d'une chose à juger : `n` et `N` passent de l'une à l'autre.
    pub fn several(&self) -> bool {
        self.order.len() > 1
    }

    /// Rang de ce qu'on regarde parmi ses pareils, et leur nombre : le bloc 2
    /// sur 3, la deuxième modification faite ailleurs sur deux.
    pub fn position(&self) -> (usize, usize) {
        match self.slot() {
            Slot::Block(at) => (at + 1, self.items.len()),
            Slot::Follow(at) => (at + 1, self.follows.len()),
        }
    }

    fn verdict(&self, slot: Slot) -> Verdict {
        match slot {
            Slot::Block(at) => self.items[at].verdict,
            Slot::Follow(at) => self.follows[at].verdict,
        }
    }

    fn set(&mut self, slot: Slot, verdict: Verdict) {
        match slot {
            Slot::Block(at) => self.items[at].verdict = verdict,
            Slot::Follow(at) => self.follows[at].verdict = verdict,
        }
    }

    /// Le fichier où se trouve ce qu'on regarde.
    fn shown_file(&self) -> usize {
        self.follow().map_or(self.file, |follow| follow.file)
    }

    /// Les blocs d'un fichier dont la proposition attend encore son sort.
    pub fn open_in(&self, file: usize) -> impl Iterator<Item = usize> + '_ {
        let blocks = self.items.iter().filter(move |item| file == self.file && item.verdict == Verdict::Open).map(|item| item.seg);
        let follows = self.follows.iter().filter(move |follow| follow.file == file && follow.verdict == Verdict::Open).filter_map(|follow| follow.seg);
        blocks.chain(follows)
    }

    /// Ce qui est encore à juger de plus proche, dans un sens ou l'autre, en
    /// faisant le tour.
    fn next_open(&self, delta: isize) -> Option<usize> {
        let count = self.order.len() as isize;
        (1..=count).map(|step| (self.at as isize + step * delta.signum()).rem_euclid(count) as usize).find(|at| self.verdict(self.order[*at]) == Verdict::Open)
    }

    /// Où mènent les flèches depuis ce qu'on regarde, pour le dire à l'écran :
    /// ce qui précède à gauche, ce qui suit à droite, parmi ce qui est encore
    /// à juger. Une proposition qui demande une modification ailleurs se lit
    /// alors « → change in sort.ts » au-dessus de son bloc, et l'on sait qu'il y
    /// a un autre fichier à regarder, et par où. Rien quand il n'y a rien d'autre.
    pub fn ways(&self) -> Option<String> {
        let name = |at: usize| match self.order[at] {
            Slot::Block(_) if self.items.len() == 1 => "the block".to_string(),
            Slot::Block(block) => format!("block {}", block + 1),
            Slot::Follow(follow) => format!("change in {}", self.follows[follow].edit.path.rsplit('/').next().unwrap_or_default()),
        };
        let (before, after) = (self.next_open(-1).filter(|at| *at != self.at)?, self.next_open(1).filter(|at| *at != self.at)?);
        Some(match before == after {
            // Une seule autre chose à juger : la flèche dit de quel côté elle est.
            true if after > self.at => format!("→ {}", name(after)),
            true => format!("← {}", name(before)),
            false => format!("← {} · {} →", name(before), name(after)),
        })
    }

    /// Tout ce qui attend encore prend ce sort.
    fn settle_all(&mut self, verdict: Verdict) {
        for slot in self.order.clone() {
            if self.verdict(slot) == Verdict::Open {
                self.set(slot, verdict);
            }
        }
    }
}

/// Une sélection en cours, à la manière de vi : son ancre, et si elle prend les
/// lignes entières. L'autre bout, c'est le curseur — les mouvements l'étendent
/// sans rien avoir à faire de plus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pick {
    pub row: usize,
    pub col: usize,
    pub lines: bool,
}

impl Pick {
    /// Les rangées prises, de la première à la dernière.
    pub fn rows(&self, cursor: usize) -> std::ops::RangeInclusive<usize> {
        self.row.min(cursor)..=self.row.max(cursor)
    }

    /// Ce qui est pris dans une rangée, en caractères : rien si elle est hors de
    /// la sélection. Une ligne entière vaut `0..len`.
    pub fn marked(&self, row: usize, cursor: (usize, usize), len: usize) -> Option<std::ops::Range<usize>> {
        let (top, bottom) = (self.row.min(cursor.0), self.row.max(cursor.0));
        if row < top || row > bottom {
            return None;
        }
        if self.lines {
            return Some(0..len.max(1));
        }
        // Les deux bouts d'une sélection de caractères, dans l'ordre de lecture.
        let (first, last) = match (self.row, self.col) <= cursor {
            true => ((self.row, self.col), cursor),
            false => (cursor, (self.row, self.col)),
        };
        let from = if row == first.0 { first.1 } else { 0 };
        let to = if row == last.0 { (last.1 + 1).min(len) } else { len };
        Some(from..to.max(from))
    }
}

/// Ce que la saisie du bas attend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asking {
    /// Un motif à chercher, cherché à chaque touche.
    Find,
    /// Une consigne de plus pour le modèle, lue à la fin.
    Note,
    /// Un fichier à ouvrir à côté, choisi dans la liste qui suit la saisie.
    Open,
}

pub struct App {
    pub repo: Repo,
    pub plain: bool,
    pub syntax: bool,
    pub files: Vec<File>,
    pub current: usize,
    /// Nom de notre côté, et ce qui arrive : la branche de chacun, et son
    /// commit quand il n'en est pas la tête.
    pub ours: String,
    pub incoming: Incoming,
    pub mode: Mode,
    pub keys: Keys,
    pub wrap: bool,
    pub help: bool,
    /// Recherche ou consigne en cours de saisie.
    pub prompt: Option<String>,
    pub asking: Asking,
    /// Le choix d'un fichier à ouvrir à côté, pendant sa saisie.
    pub picker: Option<Picker>,
    /// Sélection en cours dans le résultat.
    pub pick: Option<Pick>,
    /// La consigne en cours de saisie vaut pour tous les conflits du fichier.
    note_all: bool,
    /// Le journal de la dernière demande finie, à relire après coup ; et sa
    /// lecture à l'écran, ou celle de la demande en cours.
    pub journal: Option<Journal>,
    pub trace: Option<Trace>,
    /// L'historique du fichier ou du bloc, ouvert par `L`.
    pub history: Option<History>,
    /// Demande au modèle en cours, et proposition à l'examen.
    pub pending: Option<Pending>,
    pub review: Option<Review>,
    /// Curseur, vue et recherche d'avant la saisie, pour y revenir.
    before_find: Option<(usize, usize, usize, usize, Option<Find>)>,
    pub confirm: Option<Confirm>,
    flash: Flash,
    pub(crate) clipboard: Clipboard,
    pub hit: HitMap,
    /// Rangées visibles dans le corps, au dernier dessin.
    pub page: usize,
    pub should_quit: bool,
}

impl App {
    /// Ouvre les fichiers en conflit du dépôt ; aucun n'est lu avant qu'on y arrive.
    pub fn open(repo: Repo, plain: bool, syntax: bool) -> Result<App> {
        let files = git::unmerged(&repo.root)?;
        let mut app = App {
            ours: git::ours(&repo.root, &repo.head),
            incoming: git::incoming(&repo.root),
            repo,
            plain,
            syntax,
            files: files.into_iter().map(File::conflicted).collect(),
            current: 0,
            mode: Mode::Normal,
            keys: Keys::default(),
            wrap: false,
            help: false,
            prompt: None,
            asking: Asking::Find,
            picker: None,
            pick: None,
            note_all: false,
            journal: None,
            trace: None,
            history: None,
            pending: None,
            review: None,
            before_find: None,
            confirm: None,
            flash: Flash::default(),
            clipboard: Clipboard::default(),
            hit: HitMap::default(),
            page: 20,
            should_quit: false,
        };
        app.read_current();
        Ok(app)
    }

    /// Un mot à l'ouverture : ce que la configuration n'a pas pu lire.
    pub fn note(&mut self, text: impl Into<String>) {
        self.flash.set(text);
    }

    pub fn flash(&self) -> Option<&str> {
        self.flash.text()
    }

    pub fn tick(&mut self) -> bool {
        let mut dirty = self.flash.expire();
        if let Some(history) = &mut self.history {
            dirty |= history.poll();
        }
        // La demande au modèle avance dans son fil : on regarde où elle en est,
        // sans jamais attendre.
        if let Some(pending) = &mut self.pending {
            match pending.ask.poll() {
                Some(answer) => {
                    let Some(pending) = self.pending.take() else { return dirty };
                    let Pending { ask, file, segs } = pending;
                    // Le journal survit à la demande : c'est après un échec
                    // qu'on a le plus besoin de le lire.
                    self.journal = Some(ask.into_journal());
                    match answer {
                        Ok(proposals) => self.open_review(file, &segs, proposals),
                        // Le raccourci d'abord : sur un écran étroit, c'est la fin
                        // du message qui se perd.
                        Err(why) => self.flash.set(format!("The model stopped · Alt+R tells more · {}", trim(&why))),
                    }
                    dirty = true;
                }
                // Les secondes qui passent et l'outil en cours s'affichent.
                None => dirty |= pending.ask.moved(),
            }
        }
        dirty
    }

    pub fn busy(&self) -> bool {
        self.flash.is_shown() || self.pending.is_some() || self.history.as_ref().is_some_and(History::loading)
    }

    pub fn file(&self) -> Option<&File> {
        self.files.get(self.current)
    }

    pub fn sheet(&self) -> Option<&Sheet> {
        self.file().and_then(File::sheet)
    }

    pub fn sheet_mut(&mut self) -> Option<&mut Sheet> {
        match self.files.get_mut(self.current).map(|file| &mut file.state) {
            Some(FileState::Open(sheet)) => Some(sheet),
            _ => None,
        }
    }

    /// Fichiers dont le résultat n'est pas écrit.
    fn unsaved(&self) -> usize {
        self.files.iter().filter(|file| file.dirty()).count()
    }

    /// Lit le fichier courant s'il ne l'a pas encore été.
    fn read_current(&mut self) {
        let (root, syntax) = (self.repo.root.clone(), self.syntax);
        let Some(file) = self.files.get_mut(self.current) else { return };
        if matches!(file.state, FileState::Unread) {
            let versions = match file.beside {
                true => git::beside(&root, &file.entry.path),
                false => git::versions(&root, &file.entry),
            };
            file.state = match versions {
                Ok(versions) => FileState::Open(Box::new(Sheet::new(&versions, &file.entry.path, syntax, file.beside))),
                Err(why) => FileState::Refused(why),
            };
            // Le résultat repart des versions de l'index, pas du fichier de travail.
            if file.sheet().is_some_and(|sheet| sheet.edited) {
                self.flash.set("This file was already edited by hand: saving replaces it");
            }
        }
    }

    /// Vrai si l'action change le résultat. Tant que le modèle travaille sur un
    /// bloc, le document ne bouge pas : sa proposition viserait sinon un bloc
    /// qui n'est plus celui qu'il a lu.
    fn changes(action: &Action) -> bool {
        match action {
            // Copier ne change rien ; le reste de l'édition, si.
            Action::Edit(Edit::YankLine | Edit::YankWhat(_)) => false,
            Action::Edit(_)
            | Action::Take(_)
            | Action::Dismiss
            | Action::Merge { .. }
            | Action::Save
            | Action::Stage
            | Action::Reload
            | Action::Cut
            | Action::Accept => true,
            _ => false,
        }
    }

    pub fn apply(&mut self, action: Action) {
        // Pendant l'attente, le résultat est en lecture seule : on peut lire,
        // chercher, copier, changer de fichier, mais pas écrire.
        if self.pending.is_some() && Self::changes(&action) {
            self.flash.set("The model is working on this block · Esc gives it up");
            return;
        }
        // Une proposition à l'examen se juge avant qu'on écrive : elle repart du
        // résultat d'avant à chaque idée essayée, et une retouche s'y perdrait.
        if self.review.is_some() && Self::changes(&action) && !matches!(action, Action::Accept) {
            self.flash.set("Decide on the proposal first: Enter keeps it, Esc refuses it");
            return;
        }
        // Pendant l'examen, c'est lui qui mène d'un fichier à l'autre.
        if self.review.is_some() && matches!(action, Action::Open) {
            self.flash.set("Decide on the proposal first: Enter keeps it, Esc refuses it");
            return;
        }
        // L'historique ouvert retient tout : on le lit, on y copie, on le referme.
        // `Ctrl+C` le referme et quitte, comme partout.
        if matches!(action, Action::Quit) {
            self.history = None;
        }
        if let Some(history) = &mut self.history {
            match action {
                Action::HistoryKey(key) => match history.key(key, &mut self.clipboard) {
                    Outcome::Close => self.history = None,
                    Outcome::Said(told) => self.flash.set(told),
                    Outcome::Open(_) | Outcome::Stay => {}
                },
                Action::HistoryScroll(delta) => history.scroll_by(delta),
                Action::HistoryClick(column, row) => history.click(column, row),
                _ => {}
            }
            return;
        }
        // Une question attend sa réponse : toute autre touche l'annule.
        if let Some(confirm) = self.confirm.take() {
            match (action, confirm) {
                (Action::Answer(true), Confirm::Quit) => self.should_quit = true,
                (Action::Answer(true), Confirm::Reload) => self.reload(),
                (Action::Answer(true), Confirm::Stage) => {
                    self.with_sheet(|sheet| sheet.owed.clear());
                    self.stage();
                }
                _ => {}
            }
            return;
        }
        let (mode, page) = (self.mode, self.page);
        match action {
            Action::Quit => match self.unsaved() {
                0 => self.should_quit = true,
                _ => self.confirm = Some(Confirm::Quit),
            },
            Action::Back => self.back(),
            Action::Help => self.help = !self.help,
            Action::Move(delta) => self.with_sheet(|sheet| sheet.move_rows(delta, mode)),
            Action::Page(delta) => self.with_sheet(|sheet| sheet.move_rows(delta * page.saturating_sub(2).max(1) as isize, mode)),
            Action::Top => self.with_sheet(|sheet| sheet.move_rows(isize::MIN / 2, mode)),
            Action::Bottom => self.with_sheet(|sheet| sheet.move_rows(isize::MAX / 2, mode)),
            Action::Scroll(delta) => self.with_sheet(|sheet| {
                let last = sheet.doc.rows().saturating_sub(1) as isize;
                sheet.top = (sheet.top as isize + delta).clamp(0, last) as usize;
                // Le curseur reste à l'écran, à distance des bords.
                let (first, last) = (sheet.top + SCROLL_MARGIN, sheet.top + page.saturating_sub(1 + SCROLL_MARGIN));
                let row = if delta > 0 { sheet.row.max(first) } else { sheet.row.min(last.max(first)) };
                sheet.move_rows(row as isize - sheet.row as isize, mode);
            }),
            Action::Edit(edit) => self.edit(edit),
            Action::Next(delta) => {
                if !self.find_step(delta) {
                    self.jump(delta, true);
                }
            }
            Action::File(delta) => {
                self.unpick();
                self.switch_file(delta);
            }
            Action::Open => self.open_picker(),
            Action::PromptMove(delta) => {
                if let Some(picker) = &mut self.picker {
                    let last = picker.found.len().saturating_sub(1) as isize;
                    picker.at = (picker.at as isize + delta).clamp(0, last) as usize;
                }
            }
            Action::Change(delta) => self.jump(delta, false),
            // Sur une sélection, ces commandes valent pour chaque bloc qu'elle
            // traverse : la sélection désigne, la touche décide.
            Action::Take(side) if self.pick.is_some() => self.take_picked(side),
            Action::Dismiss if self.pick.is_some() => self.dismiss_picked(),
            Action::Take(side) => {
                let seg = self.sheet().map(|sheet| sheet.pos().seg);
                if let Some(seg) = seg {
                    self.take(seg, side);
                }
            }
            Action::Dismiss => self.dismiss(),
            Action::Merge { all } => self.merge_simple(all),
            Action::Save => self.save(),
            Action::Stage => self.stage(),
            Action::Reload => match self.unsaved() {
                0 => self.reload(),
                _ => self.confirm = Some(Confirm::Reload),
            },
            Action::Wrap => {
                self.wrap = !self.wrap;
                self.flash.set(if self.wrap { "Long lines wrap" } else { "Long lines are cut" });
            }
            Action::Pick { lines } => self.pick(lines),
            Action::Unpick => {
                self.pick = None;
                self.flash.set("Selection dropped");
            }
            Action::Yank => self.yank(false),
            Action::Cut => self.yank(true),
            Action::Find => self.open_find(),
            Action::Propose { note, all } => match note {
                true => self.open_note(all),
                false => self.propose(all, None),
            },
            Action::History => self.open_history(),
            Action::HistoryKey(_) | Action::HistoryScroll(_) | Action::HistoryClick(..) => {}
            Action::Trace => match (self.trace.take(), self.shown_journal().is_some()) {
                (Some(_), _) => {}
                (None, true) => self.trace = Some(Trace::default()),
                (None, false) => self.flash.set("No request to the model yet: Alt+M asks one"),
            },
            Action::TraceScroll(delta) => {
                if let Some(trace) = &mut self.trace {
                    trace.back = trace.back.saturating_add_signed(delta);
                }
            }
            Action::Judge(delta) => self.judge(delta),
            Action::AcceptAll => self.accept_all(),
            Action::Accept => self.accept(),
            Action::Refuse => self.refuse(),
            Action::Explain => {
                if let Some(review) = &mut self.review {
                    review.explain = !review.explain;
                }
            }
            Action::Idea(delta) => self.other_idea(delta),
            Action::PromptKey(c) => {
                if let Some(query) = &mut self.prompt {
                    query.push(c);
                    self.prompt_live();
                }
            }
            Action::PromptBackspace => {
                if let Some(query) = &mut self.prompt {
                    query.pop();
                    self.prompt_live();
                }
            }
            Action::PromptPaste => {
                // Coller dans une saisie, c'est taper son contenu d'un coup.
                let pasted = self.clipboard.paste().map(|(text, _)| text);
                let Some(line) = pasted.as_deref().and_then(|text| text.lines().next()) else { return };
                for letter in line.to_string().chars() {
                    self.apply(Action::PromptKey(letter));
                }
            }
            Action::PromptSubmit => match self.asking {
                Asking::Find => self.close_find(true),
                Asking::Note => {
                    let note = self.prompt.take();
                    self.propose(self.note_all, note);
                }
                Asking::Open => {
                    self.prompt = None;
                    let Some(picker) = self.picker.take() else { return };
                    match picker.found.get(picker.at) {
                        Some(path) => drop(self.open_beside(path)),
                        None => self.flash.set("No file of the repository matches"),
                    }
                }
            },
            Action::PromptCancel => match self.asking {
                Asking::Find => self.close_find(false),
                Asking::Note => self.prompt = None,
                Asking::Open => (self.prompt, self.picker) = (None, None),
            },
            Action::Click(at) => self.click(at),
            Action::Answer(_) | Action::Redraw => {}
        }
    }

    fn with_sheet(&mut self, act: impl FnOnce(&mut Sheet)) {
        if let Some(sheet) = self.sheet_mut() {
            act(sheet);
        }
    }

    /// La saisie a changé : ce qui la suit en direct se remet à jour.
    fn prompt_live(&mut self) {
        match self.asking {
            Asking::Find => self.find_live(),
            Asking::Open => {
                let query = self.prompt.clone().unwrap_or_default();
                if let Some(picker) = &mut self.picker {
                    picker.search(&query);
                }
            }
            Asking::Note => {}
        }
    }

    /// `f` : choisir un fichier du dépôt à ouvrir à côté des conflits.
    fn open_picker(&mut self) {
        self.leave_insert();
        self.pick = None;
        self.asking = Asking::Open;
        self.picker = Some(Picker::new(git::files(&self.repo.root)));
        self.prompt = Some(String::new());
    }

    /// Ouvre un fichier à côté des conflits, ou y retourne s'il est déjà là —
    /// en conflit ou non. Faux, et pourquoi, s'il ne s'ouvre pas ici.
    pub(crate) fn open_beside(&mut self, path: &str) -> bool {
        self.leave_insert();
        self.pick = None;
        let known = self.files.len();
        match self.beside_file(path) {
            Ok(at) => {
                self.current = at;
                self.read_current();
                if at >= known {
                    self.flash.set(format!("Opened {path} beside the conflicts"));
                }
                true
            }
            Err(why) => {
                self.flash.set(format!("{path} does not open here: {why}"));
                false
            }
        }
    }

    /// Le rang d'un fichier parmi ceux de l'outil, ouvert à côté s'il n'y est
    /// pas encore. On ne s'y rend pas : c'est à qui le demande d'en décider.
    fn beside_file(&mut self, path: &str) -> Result<usize, String> {
        if let Some(at) = self.files.iter().position(|file| file.entry.path == path) {
            return Ok(at);
        }
        let versions = git::beside(&self.repo.root, path)?;
        let mut file = File::opened_beside(path);
        file.state = FileState::Open(Box::new(Sheet::new(&versions, path, self.syntax, true)));
        self.files.push(file);
        Ok(self.files.len() - 1)
    }

    /// Le fichier qu'on regarde est ouvert à côté des conflits.
    pub fn beside(&self) -> bool {
        self.file().is_some_and(|file| file.beside)
    }

    fn back(&mut self) {
        if self.help {
            self.help = false;
        } else if let Some(sheet) = self.sheet_mut() {
            sheet.find = None;
        }
    }

    /// Applique une commande d'édition au résultat.
    fn edit(&mut self, edit: Edit) {
        // `y` suivi d'autre chose que `y` : l'éditeur ne sait pas ce que c'est.
        if let Edit::YankWhat(what) = edit {
            return self.yank_what(what);
        }
        // Le registre se lit avant d'emprunter la feuille.
        let pasted = matches!(edit, Edit::Paste { .. }).then(|| self.clipboard.paste()).flatten();
        let mode = self.mode;
        let Some(sheet) = self.sheet_mut() else { return };
        sheet.settle(mode);
        let pos = sheet.pos();
        let number = sheet.doc.line_number(pos);
        let line = sheet.line().unwrap_or("").to_string();
        // Les blancs qui ouvrent la ligne : une ligne ouverte dessous les reprend.
        let indent: String = line.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
        let mut next_mode = mode;
        let mut said = None;
        // Ce que la commande copie, mis au registre une fois la feuille rendue.
        let mut yanked = None;
        let mut picked_no_more = false;
        match edit {
            Edit::Left => sheet.col = sheet.col.saturating_sub(1),
            Edit::Right => sheet.col = (sheet.col + 1).min(edit::last_col(&line, mode)),
            Edit::LineStart => sheet.col = 0,
            Edit::LineEnd => sheet.col = edit::last_col(&line, mode),
            Edit::FirstWord => sheet.col = edit::first_word(&line),
            Edit::WordNext => sheet.col = edit::word_next(&line, sheet.col).min(edit::last_col(&line, mode)),
            Edit::WordPrev => sheet.col = edit::word_prev(&line, sheet.col),
            Edit::WordEnd => sheet.col = edit::word_end(&line, sheet.col).min(edit::last_col(&line, mode)),
            Edit::Insert(entry) => {
                sheet.record();
                next_mode = Mode::Insert;
                picked_no_more = true;
                match entry {
                    Entry::Here => {}
                    Entry::After => sheet.col = (sheet.col + 1).min(line.chars().count()),
                    Entry::LineStart => sheet.col = edit::first_word(&line),
                    Entry::LineEnd => sheet.col = line.chars().count(),
                    Entry::Below | Entry::Above => {
                        let (mut pos, mut col) = (sheet.doc.open_line(pos, entry == Entry::Below), 0);
                        for c in indent.chars() {
                            (pos, col) = sheet.doc.insert_char(pos, col, c);
                        }
                        sheet.go(pos, col);
                        sheet.changed(number);
                    }
                }
            }
            Edit::Leave => {
                next_mode = Mode::Normal;
                sheet.col = sheet.col.saturating_sub(1);
                // Rien n'a été tapé : il n'y a rien à défaire.
                if sheet.undo.last().is_some_and(|step| sheet.doc.same_as(&step.segs)) {
                    sheet.undo.pop();
                }
            }
            Edit::Type(c) => {
                let (pos, col) = sheet.doc.insert_char(pos, sheet.col, c);
                sheet.go(pos, col);
                sheet.changed(number);
            }
            Edit::Newline => {
                let keep: String = indent.chars().take(sheet.col).collect();
                let (mut pos, mut col) = sheet.doc.split_line(pos, sheet.col);
                for c in keep.chars() {
                    (pos, col) = sheet.doc.insert_char(pos, col, c);
                }
                sheet.go(pos, col);
                sheet.changed(number);
            }
            Edit::Backspace => {
                let (pos, col) = sheet.doc.backspace(pos, sheet.col);
                sheet.go(pos, col);
                sheet.changed(number.saturating_sub(1));
            }
            Edit::Delete => {
                if mode == Mode::Normal {
                    sheet.record();
                }
                let (pos, col) = sheet.doc.remove_char(pos, sheet.col);
                sheet.go(pos, col);
                sheet.changed(number);
            }
            Edit::DeleteLine => {
                if sheet.doc.line(pos).is_some() {
                    sheet.record();
                    sheet.doc.delete_line(pos);
                    sheet.changed(number);
                } else {
                    said = Some("No line to delete here");
                }
            }
            Edit::YankLine => match sheet.doc.line(pos) {
                Some(line) => yanked = Some(line.to_string()),
                None => said = Some("No line to copy here"),
            },
            // Traitée plus haut.
            Edit::YankWhat(_) => {}
            Edit::Paste { before } => match &pasted {
                None => said = Some("Nothing to paste"),
                Some((text, Copied::Lines)) => {
                    sheet.record();
                    // Les lignes s'ouvrent l'une après l'autre, chacune sous la
                    // précédente : la première au-dessus ou au-dessous, selon.
                    let (mut at, mut below) = (pos, !before);
                    for added in text.split('\n') {
                        at = sheet.doc.open_line(at, below);
                        let mut col = 0;
                        for letter in added.chars() {
                            (at, col) = sheet.doc.insert_char(at, col, letter);
                        }
                        below = true;
                    }
                    sheet.go(at, 0);
                    sheet.changed(number);
                }
                Some((text, Copied::Chars)) => {
                    sheet.record();
                    // Après le curseur, comme le veut `p`, sauf en fin de ligne.
                    let start = match before {
                        true => sheet.col,
                        false => (sheet.col + 1).min(line.chars().count()),
                    };
                    let (mut at, mut col) = (pos, start);
                    for letter in text.chars() {
                        (at, col) = match letter {
                            '\n' => sheet.doc.split_line(at, col),
                            letter => sheet.doc.insert_char(at, col, letter),
                        };
                    }
                    sheet.go(at, col.saturating_sub(1));
                    sheet.changed(number);
                }
            },
            Edit::Undo | Edit::Redo => {
                let (from, to) = if edit == Edit::Undo { (&mut sheet.undo, &mut sheet.redo) } else { (&mut sheet.redo, &mut sheet.undo) };
                match from.pop() {
                    Some(step) => {
                        to.push(Step { segs: sheet.doc.snapshot(), row: sheet.row, col: sheet.col });
                        sheet.doc.restore(step.segs);
                        (sheet.row, sheet.col) = (step.row, step.col);
                        sheet.changed(0);
                    }
                    None if edit == Edit::Undo => said = Some("Already at the oldest change"),
                    None => said = Some("Already at the newest change"),
                }
            }
        }
        sheet.settle(next_mode);
        sheet.keep_column();
        self.mode = next_mode;
        if picked_no_more {
            self.pick = None;
        }
        if let Some(text) = yanked {
            let told = self.clipboard.yank_and_tell(&text, Copied::Lines);
            self.flash.set(told);
        }
        if let Some(said) = said {
            self.flash.set(said);
        }
    }

    /// `L` : ce que chaque côté a fait du bloc sous le curseur depuis l'ancêtre
    /// commun, ou du fichier quand le curseur n'est sur aucun changement. C'est
    /// le contexte d'une décision : qui a changé quoi, et pourquoi.
    fn open_history(&mut self) {
        let Some(path) = self.file().map(|file| file.entry.path.clone()) else {
            return self.flash.set("No file to read the history of");
        };
        // Les lignes du bloc de chaque côté, comptées de 1 dans sa version du
        // fichier. Un côté qui n'en a aucune n'a que l'historique du fichier.
        let block = self.sheet().and_then(|sheet| sheet.doc.segs.get(sheet.pos().seg)).filter(|segment| segment.kind != Kind::Equal);
        let lines = |range: &Range<usize>| (!range.is_empty()).then_some((range.start + 1, range.end));
        let (left, mut right) = block.map_or((None, None), |segment| (lines(&segment.left), lines(&segment.right)));
        // À côté des conflits, la colonne de droite est le fichier du disque,
        // pas la version qui arrive : de ce côté, il reste l'histoire du fichier.
        if self.beside() {
            right = None;
        }
        let sides = match self.incoming.head {
            // Rien ne désigne ce qui arrive — un `stash pop` : il reste notre histoire.
            "" => vec![history::Side { title: "History".to_string(), tip: "HEAD".to_string(), since: None, lines: left }],
            theirs => vec![
                history::Side { title: format!("Ours · {}", self.ours), tip: "HEAD".to_string(), since: Some(theirs.to_string()), lines: left },
                history::Side { title: format!("Theirs · {}", self.incoming.name), tip: theirs.to_string(), since: Some("HEAD".to_string()), lines: right },
            ],
        };
        self.history = Some(History::open(&self.repo.root, &path, sides, false));
    }

    /// Les lignes d'un côté pour le bloc sous le curseur ; `None` hors d'un
    /// changement, ou quand ce côté n'y a aucune ligne.
    fn side_lines(&self, side: Side) -> Option<String> {
        let sheet = self.sheet()?;
        let segment = sheet.doc.segs.get(sheet.pos().seg).filter(|segment| segment.kind != Kind::Equal)?;
        let lines = match side {
            Side::Left => sheet.doc.ours.get(segment.left.clone())?,
            Side::Right => sheet.doc.theirs.get(segment.right.clone())?,
        };
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    /// Le sous-menu de `y` : la touche, ce qu'elle copie, et si elle a de quoi
    /// ici. Les côtés portent les touches qui les prennent, `>` et `<`.
    pub fn copy_menu(&self) -> Vec<(char, &'static str, bool)> {
        let line = self.sheet().is_some_and(|sheet| sheet.line().is_some());
        let file = self.file().is_some();
        vec![
            ('y', "this line", line),
            ('>', "ours, for this block", self.side_lines(Side::Left).is_some()),
            ('<', if self.beside() { "the file on disk, for this block" } else { "theirs, for this block" }, self.side_lines(Side::Right).is_some()),
            ('f', "file path", file),
            ('n', "file name", file),
            ('p', "full path, on the disk", file),
        ]
    }

    /// `y` puis une touche : un côté du bloc, ou le chemin du fichier. Les
    /// lettres du chemin sont celles de `gitlog`.
    fn yank_what(&mut self, what: char) {
        let path = self.file().map(|file| file.entry.path.clone());
        let side = match what {
            '>' => Some(Side::Left),
            '<' => Some(Side::Right),
            _ => None,
        };
        if let Some(side) = side {
            let told = match self.side_lines(side) {
                // Des lignes entières : `p` les rend sous le curseur.
                Some(lines) => self.clipboard.yank_and_tell(&lines, Copied::Lines),
                None => "No lines on that side under the cursor".to_string(),
            };
            return self.flash.set(told);
        }
        let text = match (what, path) {
            ('f', Some(path)) => path,
            ('n', Some(path)) => path.rsplit('/').next().unwrap_or_default().to_string(),
            ('p', Some(path)) => {
                let full = self.repo.root.join(path).display().to_string();
                if cfg!(windows) { full.replace('/', "\\") } else { full }
            }
            _ => return,
        };
        let told = self.clipboard.copy_and_tell(&text);
        self.flash.set(told);
    }

    /// Ce qu'il reste à régler dans le fichier, pour finir un message.
    pub(crate) fn left_to_do(sheet: &Sheet) -> String {
        match sheet.unresolved() {
            0 => "no conflict left: Ctrl+S saves, S stages".to_string(),
            1 => "1 conflict left".to_string(),
            n => format!("{n} conflicts left"),
        }
    }

    /// Prend un côté dans le bloc `seg`.
    fn take(&mut self, seg: usize, side: Side) {
        let (mode, beside) = (self.mode, self.beside());
        let Some(sheet) = self.sheet_mut() else { return };
        let Some(segment) = sheet.doc.segs.get(seg).filter(|segment| segment.kind != Kind::Equal) else {
            self.flash.set("No change under the cursor");
            return;
        };
        let conflict = segment.kind == Kind::Conflict;
        let added = conflict && segment.state(side.other()) == State::Applied && segment.state(side) != State::Applied;
        let number = sheet.doc.line_number(Pos { seg, line: 0 });
        let row = sheet.doc.seg_row(seg);
        sheet.record();
        sheet.doc.take(seg, side);
        (sheet.row, sheet.col) = (row, 0);
        sheet.changed(number);
        sheet.settle(mode);
        sheet.keep_column();
        let name = match (side, beside) {
            (Side::Left, _) => "ours",
            (Side::Right, false) => "theirs",
            (Side::Right, true) => "the file on disk",
        };
        let mut said = if added { format!("Added {name} below") } else { format!("Took {name}") };
        if conflict {
            said = format!("{said} · {}", Self::left_to_do(sheet));
        }
        self.flash.set(said);
    }

    /// `>` et `<` sur une sélection : prend ce côté dans chaque bloc qu'elle
    /// traverse, en un seul pas à défaire.
    fn take_picked(&mut self, side: Side) {
        let Some(pick) = self.pick.take() else { return };
        let mode = self.mode;
        let Some(sheet) = self.sheet_mut() else { return };
        let segs: Vec<usize> =
            sheet.doc.segs_in(pick.rows(sheet.row)).into_iter().filter(|seg| sheet.doc.segs[*seg].kind != Kind::Equal).collect();
        if segs.is_empty() {
            self.flash.set("No change in the selection");
            return;
        }
        sheet.record();
        // Par la fin : un bloc réglé ne décale jamais ceux qui le précèdent.
        for seg in segs.iter().rev() {
            sheet.doc.take(*seg, side);
        }
        sheet.changed(0);
        sheet.settle(mode);
        sheet.keep_column();
        let name = if side == Side::Left { "ours" } else { "theirs" };
        let said = match segs.len() {
            1 => format!("Took {name} · {}", Self::left_to_do(sheet)),
            count => format!("Took {name} in {count} blocks · {}", Self::left_to_do(sheet)),
        };
        self.flash.set(said);
    }

    /// `Espace` sur une sélection : tient pour réglés, tels quels, les conflits
    /// qu'elle traverse.
    fn dismiss_picked(&mut self) {
        let Some(pick) = self.pick.take() else { return };
        let Some(sheet) = self.sheet_mut() else { return };
        let segs: Vec<usize> = sheet.doc.segs_in(pick.rows(sheet.row)).into_iter().filter(|seg| sheet.doc.segs[*seg].pending()).collect();
        if segs.is_empty() {
            self.flash.set("No pending conflict in the selection");
            return;
        }
        sheet.record();
        for seg in segs.iter().rev() {
            sheet.doc.dismiss(*seg);
        }
        sheet.changed(usize::MAX);
        let said = match segs.len() {
            1 => format!("Kept the result as it is · {}", Self::left_to_do(sheet)),
            count => format!("Kept {count} results as they are · {}", Self::left_to_do(sheet)),
        };
        self.flash.set(said);
    }

    fn dismiss(&mut self) {
        let Some(sheet) = self.sheet_mut() else { return };
        let seg = sheet.pos().seg;
        if !sheet.doc.segs.get(seg).is_some_and(|segment| segment.pending()) {
            self.flash.set("No pending conflict under the cursor");
            return;
        }
        sheet.record();
        sheet.doc.dismiss(seg);
        sheet.changed(usize::MAX);
        let said = format!("Kept the result as it is · {}", Self::left_to_do(sheet));
        self.flash.set(said);
    }

    /// `m` / `M` : règle mot à mot le conflit sous le curseur, ou tous ceux du
    /// fichier qui s'y prêtent, en un seul pas à défaire.
    fn merge_simple(&mut self, all: bool) {
        // Une sélection désigne les conflits à fusionner, à la place du curseur.
        let pick = if all { None } else { self.pick.take() };
        let Some(sheet) = self.sheet_mut() else { return };
        let here = sheet.pos().seg;
        let segs: Vec<usize> = match (all, pick) {
            (true, _) => (0..sheet.doc.segs.len()).collect(),
            (false, Some(pick)) => sheet.doc.segs_in(pick.rows(sheet.row)),
            (false, None) => vec![here],
        };
        sheet.record();
        let merged: Vec<usize> = segs.into_iter().filter(|&seg| sheet.doc.merge_simple(seg)).collect();
        if merged.is_empty() {
            sheet.undo.pop();
            let pending = sheet.doc.segs.get(here).is_some_and(|segment| segment.pending());
            self.flash.set(match (all, pending) {
                (true, _) => "No conflict in this file merges word to word".to_string(),
                (false, true) => "The two sides changed the same words here".to_string(),
                (false, false) => "No pending conflict under the cursor".to_string(),
            });
            return;
        }
        // Le curseur suit son bloc, dont les lignes ont changé.
        let row = sheet.doc.seg_row(here.min(sheet.doc.segs.len().saturating_sub(1)));
        (sheet.row, sheet.col) = (row, 0);
        sheet.changed(sheet.doc.line_number(Pos { seg: merged[0], line: 0 }));
        sheet.settle(Mode::Normal);
        sheet.keep_column();
        let what = match merged.len() {
            1 => "Merged a conflict word to word".to_string(),
            n => format!("Merged {n} conflicts word to word"),
        };
        let said = format!("{what} · {}", Self::left_to_do(sheet));
        self.flash.set(said);
    }

    /// Saute au conflit (`pending`) ou au changement suivant ou précédent. Les
    /// conflits se parcourent en boucle.
    fn jump(&mut self, delta: isize, pending: bool) {
        let (mode, page) = (self.mode, self.page);
        let Some(sheet) = self.sheet_mut() else { return };
        let (here, count) = (sheet.pos().seg, sheet.doc.segs.len());
        if count == 0 {
            return;
        }
        let wanted = |seg: &usize| {
            let segment = &sheet.doc.segs[*seg];
            if pending { segment.pending() } else { segment.kind != Kind::Equal }
        };
        let found = match (delta > 0, pending) {
            (true, true) => (here + 1..count).chain(0..=here).find(wanted),
            (false, true) => (0..here).rev().chain((here..count).rev()).find(wanted),
            (true, false) => (here + 1..count).find(wanted),
            (false, false) => (0..here).rev().find(wanted),
        };
        let Some(seg) = found else {
            self.flash.set(if pending { "No conflict left in this file" } else { "No more changes" });
            return;
        };
        (sheet.row, sheet.col) = (sheet.doc.seg_row(seg), 0);
        sheet.settle(mode);
        sheet.keep_column();
        sheet.reveal(page);
    }

    /// Passe au fichier en conflit suivant ou précédent.
    fn switch_file(&mut self, delta: isize) {
        let last = self.files.len().saturating_sub(1) as isize;
        let to = (self.current as isize + delta).clamp(0, last) as usize;
        if to == self.current {
            self.flash.set(match (delta > 0, self.files.iter().any(|file| file.beside)) {
                (true, false) => "Last conflicted file · f opens another file beside",
                (true, true) => "Last file",
                (false, _) => "First conflicted file",
            });
            return;
        }
        self.leave_insert();
        self.current = to;
        self.read_current();
    }

    /// Quitte le mode insertion, comme le ferait `Esc`.
    /// La sélection ne suit pas ailleurs : changer de fichier ou se mettre à
    /// écrire l'abandonne.
    fn unpick(&mut self) {
        self.pick = None;
    }

    fn leave_insert(&mut self) {
        if self.mode == Mode::Insert {
            self.edit(Edit::Leave);
        }
        self.keys.clear();
    }

    /// Écrit le résultat dans le fichier de travail ; faux si l'écriture échoue.
    fn write(&mut self) -> bool {
        let root = self.repo.root.clone();
        let Some(file) = self.files.get_mut(self.current) else { return false };
        let FileState::Open(sheet) = &mut file.state else { return false };
        match git::save(&root, &file.entry.path, &sheet.doc.text()) {
            Ok(()) => {
                (sheet.dirty, sheet.saved) = (false, true);
                true
            }
            Err(err) => {
                self.flash.set(format!("{err:#}"));
                false
            }
        }
    }

    fn save(&mut self) {
        if !self.write() {
            return;
        }
        let Some(file) = self.file() else { return };
        let said = match file.sheet().map_or(0, Sheet::unresolved) {
            0 => format!("Saved {} · S stages it", file.entry.path),
            1 => format!("Saved {} · 1 conflict still holds the base", file.entry.path),
            n => format!("Saved {} · {n} conflicts still hold the base", file.entry.path),
        };
        self.flash.set(said);
    }

    /// Écrit le résultat puis le remet à git : le conflit du fichier est réglé.
    fn stage(&mut self) {
        let beside = self.beside();
        let Some(sheet) = self.sheet() else { return };
        match sheet.unresolved() {
            0 => {}
            1 => return self.flash.set("1 conflict left: take a side, or Space keeps the result as it is"),
            n => return self.flash.set(format!("{n} conflicts left: take a side, or Space keeps the result as it is")),
        }
        // Une modification demandée ailleurs a été refusée : on le rappelle une
        // fois, le temps de vérifier qu'elle est faite autrement.
        if !sheet.owed.is_empty() {
            self.confirm = Some(Confirm::Stage);
            return;
        }
        // Un fichier ouvert à côté et laissé tel quel n'est pas réécrit : il
        // est déjà, sur le disque, ce qu'on en montre.
        let write = if beside { sheet.dirty } else { sheet.dirty || !sheet.saved };
        if write && !self.write() {
            return;
        }
        let Some(path) = self.file().map(|file| file.entry.path.clone()) else { return };
        if let Err(err) = git::stage(&self.repo.root, &path) {
            return self.flash.set(format!("git add: {err:#}"));
        }
        self.with_sheet(|sheet| sheet.staged = true);
        // Au fichier suivant qui reste à régler, s'il y en a un : un conflit, ou
        // un fichier retouché à côté qui n'est pas encore remis à git.
        let count = self.files.len();
        let next = (1..count).map(|step| (self.current + step) % count).find(|&file| !self.files[file].settled());
        match next {
            Some(file) => {
                let left = self.files.iter().filter(|file| !file.settled()).count();
                self.leave_insert();
                self.current = file;
                self.read_current();
                self.flash.set(format!("Staged {path} · {left} file{} left", if left == 1 { "" } else { "s" }));
            }
            None => self.flash.set(format!("Staged {path} · {}", self.conclusion())),
        }
    }

    /// Tout est réglé : ce qu'il reste à faire. Quand git garde de quoi le
    /// montrer, `gitchange` relit d'abord ce qu'on a décidé.
    fn conclusion(&self) -> String {
        match crate::kit::git::auto_merge(&self.repo.root) {
            true => format!("all is resolved: gitchange shows what you decided, {}", self.incoming.conclusion()),
            false => format!("every conflict is resolved: {}", self.incoming.conclusion()),
        }
    }

    /// Relit les fichiers en conflit : les résultats non écrits sont perdus.
    fn reload(&mut self) {
        let path = self.file().map(|file| file.entry.path.clone());
        match git::unmerged(&self.repo.root) {
            Ok(files) => {
                // Les fichiers ouverts à côté le restent, relus du disque.
                let beside: Vec<String> = self.files.iter().filter(|file| file.beside).map(|file| file.entry.path.clone()).collect();
                self.files = files.into_iter().map(File::conflicted).collect();
                for path in beside {
                    if !self.files.iter().any(|file| file.entry.path == path) {
                        self.files.push(File::opened_beside(&path));
                    }
                }
                self.current = self.files.iter().position(|file| Some(&file.entry.path) == path.as_ref()).unwrap_or(0);
                // L'opération a pu avancer : un rebase arrêté sur le commit suivant
                // n'a plus les mêmes côtés.
                self.repo.head = git::head(&self.repo.root);
                self.ours = git::ours(&self.repo.root, &self.repo.head);
                self.incoming = git::incoming(&self.repo.root);
                (self.mode, self.prompt, self.before_find, self.picker) = (Mode::Normal, None, None, None);
                self.keys.clear();
                self.read_current();
                self.flash.set(match self.files.iter().filter(|file| !file.beside).count() {
                    0 => "No conflicted file left".to_string(),
                    1 => "1 conflicted file".to_string(),
                    n => format!("{n} conflicted files"),
                });
            }
            Err(err) => self.flash.set(format!("{err:#}")),
        }
    }

    /// `/` : ouvre la saisie d'une recherche dans le résultat.
    /// `v` et `V` : commence une sélection, ou change son grain, ou l'abandonne
    /// si on redemande le même.
    fn pick(&mut self, lines: bool) {
        self.leave_insert();
        let Some(sheet) = self.sheet() else { return };
        let (row, col) = (sheet.row, sheet.col);
        self.pick = match self.pick {
            Some(pick) if pick.lines == lines => None,
            Some(pick) => Some(Pick { lines, ..pick }),
            None => Some(Pick { row, col, lines }),
        };
        self.flash.set(match (&self.pick, lines) {
            (None, _) => "Selection dropped",
            (Some(_), true) => "Selecting lines · y copies · d cuts · Esc drops it",
            (Some(_), false) => "Selecting · y copies · d cuts · Esc drops it",
        });
    }

    /// Le texte de la sélection, et ce qu'il tient.
    fn picked(&self) -> Option<(String, Copied)> {
        let pick = self.pick?;
        let sheet = self.sheet()?;
        let kind = if pick.lines { Copied::Lines } else { Copied::Chars };
        let mut taken: Vec<String> = Vec::new();
        for row in pick.rows(sheet.row) {
            let Some(line) = sheet.doc.line(sheet.doc.at_row(row)) else {
                // Une rangée sans ligne de résultat : les colonnes des côtés y
                // sont seules, il n'y a rien à copier.
                if pick.lines {
                    continue;
                }
                taken.push(String::new());
                continue;
            };
            let Some(range) = pick.marked(row, (sheet.row, sheet.col), line.chars().count()) else { continue };
            match pick.lines {
                true => taken.push(line.to_string()),
                false => taken.push(line.chars().skip(range.start).take(range.len()).collect()),
            }
        }
        Some((taken.join("\n"), kind))
    }

    /// `y` et `d` sur une sélection : la copier, et la retirer s'il le faut.
    fn yank(&mut self, cut: bool) {
        let Some((text, kind)) = self.picked() else { return };
        let Some(pick) = self.pick.take() else { return };
        let told = self.clipboard.yank_and_tell(&text, kind);
        if cut {
            self.remove(pick, &text, kind);
        }
        self.flash.set(match cut {
            true => told.replacen("Copied", "Cut", 1),
            false => told,
        });
    }

    /// Retire du résultat ce que la sélection tenait.
    fn remove(&mut self, pick: Pick, text: &str, kind: Copied) {
        let mode = self.mode;
        let Some(sheet) = self.sheet_mut() else { return };
        let rows = pick.rows(sheet.row);
        let (first, count) = (*rows.start(), rows.count());
        let number = sheet.doc.line_number(sheet.doc.at_row(first));
        sheet.record();
        match kind {
            // Des lignes entières s'enlèvent l'une après l'autre : la suivante
            // prend chaque fois la place de celle qui part.
            Copied::Lines => {
                for _ in 0..count {
                    let pos = sheet.doc.at_row(first.min(sheet.doc.rows().saturating_sub(1)));
                    if !sheet.doc.delete_line(pos) {
                        break;
                    }
                }
                sheet.row = first;
                sheet.col = 0;
            }
            // Des caractères s'effacent par la fin : un retour arrière en tête
            // de ligne recolle les deux lignes, ce qui règle le cas d'une
            // sélection à cheval sur plusieurs.
            Copied::Chars => {
                let last = *pick.rows(sheet.row).end();
                let ahead = (pick.row, pick.col).max((sheet.row, sheet.col));
                let (mut pos, mut col) = (sheet.doc.at_row(last), ahead.1 + 1);
                col = col.min(sheet.doc.line(pos).map_or(0, |line| line.chars().count()));
                for _ in 0..text.chars().count() {
                    (pos, col) = sheet.doc.backspace(pos, col);
                }
                sheet.go(pos, col);
            }
        }
        sheet.changed(number);
        sheet.settle(mode);
        sheet.keep_column();
    }

    /// Le journal à montrer : celui de la demande en cours, sinon celui de la
    /// dernière. Vrai quand il s'écrit encore.
    pub fn shown_journal(&self) -> Option<(&Journal, bool)> {
        match &self.pending {
            Some(pending) => Some((&pending.ask.journal, true)),
            None => self.journal.as_ref().map(|journal| (journal, false)),
        }
    }

    /// `Alt+N` : une consigne de plus pour le modèle, avant de demander.
    fn open_note(&mut self, all: bool) {
        self.leave_insert();
        self.asking = Asking::Note;
        self.note_all = all;
        self.prompt = Some(String::new());
    }

    /// `Alt+M` : demande au modèle de régler le conflit sous le curseur, ceux de
    /// la sélection, ou tous ceux du fichier. Tous partent dans une seule
    /// conversation, et la demande dans un fil : on lit pendant ce temps.
    fn propose(&mut self, all: bool, note: Option<String>) {
        if self.pending.is_some() {
            self.flash.set("The model is already working; Esc gives it up");
            return;
        }
        self.leave_insert();
        // Redemander après une proposition, c'est la refuser : on repart du
        // résultat d'avant, sinon la suivante s'ajouterait par-dessus.
        if self.review.is_some() {
            self.refuse_all();
        }
        let Some(segs) = self.asked(all) else { return };
        let Some(conflict) = self.conflict(&segs) else { return };
        self.pick = None;
        match Ask::new(conflict, note) {
            Ok(ask) => self.pending = Some(Pending { ask, file: self.current, segs }),
            Err(why) => self.flash.set(trim(&why)),
        }
    }

    /// Les blocs visés par une demande : tous les conflits du fichier qui
    /// attendent, ceux que la sélection traverse, ou celui sous le curseur.
    fn asked(&mut self, all: bool) -> Option<Vec<usize>> {
        let pick = self.pick;
        let Some(sheet) = self.sheet() else {
            self.flash.set("No file open here");
            return None;
        };
        let waiting = |seg: &usize| sheet.doc.segs[*seg].kind == Kind::Conflict && sheet.doc.segs[*seg].pending();
        let segs: Vec<usize> = match (all, pick) {
            (true, _) => (0..sheet.doc.segs.len()).filter(waiting).collect(),
            (false, Some(pick)) => sheet.doc.segs_in(pick.rows(sheet.row)).into_iter().filter(waiting).collect(),
            // Sous le curseur, un conflit déjà réglé se redemande aussi.
            (false, None) => {
                let seg = sheet.pos().seg;
                sheet.doc.segs.get(seg).filter(|segment| segment.kind == Kind::Conflict).map(|_| seg).into_iter().collect()
            }
        };
        let said = match (segs.len(), all, pick.is_some()) {
            (0, true, _) => "No conflict left to resolve in this file".to_string(),
            (0, false, true) => "No pending conflict in the selection".to_string(),
            (0, false, false) => "No conflict under the cursor: Alt+M asks about a conflict".to_string(),
            (count, ..) if count > MAX_BLOCKS => format!("{count} conflicts is too many for one request: select {MAX_BLOCKS} at most"),
            _ => return Some(segs),
        };
        self.flash.set(said);
        None
    }

    /// Les blocs demandés, tels que le modèle les recevra.
    fn conflict(&mut self, segs: &[usize]) -> Option<Conflict> {
        let (root, repo) = (self.repo.root.clone(), self.repo.name.clone());
        let (operation, theirs, ours) = (self.incoming.operation.to_string(), self.incoming.name.clone(), self.ours.clone());
        let path = self.file().map(|file| file.entry.path.clone())?;
        let sheet = self.sheet()?;
        // Chaque bloc dans ses trois versions, et le résultat autour de lui.
        let lines: Vec<String> = sheet.doc.lines().map(str::to_string).collect();
        let blocks = segs
            .iter()
            .filter_map(|&seg| {
                let segment: &Segment = sheet.doc.segs.get(seg)?;
                let start = sheet.doc.line_number(Pos { seg, line: 0 });
                let (before, after) = brief::around(&lines, start.min(lines.len()), start + segment.lines.len());
                Some(Block {
                    line: start + 1,
                    base: segment.base.clone(),
                    ours: sheet.doc.ours[segment.left.clone()].to_vec(),
                    theirs: sheet.doc.theirs[segment.right.clone()].to_vec(),
                    before,
                    after,
                })
            })
            .collect();
        Some(Conflict { root, repo, path, operation, ours, theirs, blocks })
    }

    /// Fait comme si le modèle travaillait sur un bloc, pour les tests et les
    /// captures : l'attente se regarde sans fournisseur.
    #[cfg(test)]
    pub(crate) fn waiting_on(&mut self, seg: usize) {
        self.pending = Some(Pending { ask: Ask::waiting(), file: self.current, segs: vec![seg] });
    }

    /// Comme `waiting_on`, mais le test tient l'autre bout de la demande.
    #[cfg(test)]
    pub(crate) fn fed_on(&mut self, seg: usize) -> std::sync::mpsc::Sender<ai::Step> {
        let (ask, to) = Ask::fed();
        self.pending = Some(Pending { ask, file: self.current, segs: vec![seg] });
        to
    }

    /// Les propositions arrivent : elles entrent dans le résultat, et attendent
    /// leur sort. `file` et `segs` sont ceux d'alors, dans l'ordre de la
    /// demande : le curseur a pu bouger entre-temps.
    pub(crate) fn open_review(&mut self, file: usize, segs: &[usize], proposals: Vec<Proposal>) {
        let fits = self.files.get(file).and_then(File::sheet).is_some_and(|sheet| segs.iter().all(|seg| *seg < sheet.doc.segs.len()));
        if !fits {
            self.flash.set("The file changed while the model was working; ask again");
            return;
        }
        // Chaque proposition retrouve son bloc ; l'examen suit l'ordre du fichier.
        let mut items: Vec<Item> = proposals
            .into_iter()
            .filter_map(|proposal| segs.get(proposal.block).map(|&seg| Item { proposal, seg, idea: None, verdict: Verdict::Open }))
            .collect();
        items.sort_by_key(|item| item.seg);
        if items.is_empty() {
            self.flash.set("The model proposed nothing");
            return;
        }
        let got = items.len();
        let opened_from = self.files.len();
        // Ce que chaque proposition demande ailleurs trouve sa place dans son
        // fichier, ouvert à côté. Ce qui ne s'y place pas n'est pas perdu : on
        // le dit avec ce qu'il reste à vérifier.
        let mut follows: Vec<Follow> = Vec::new();
        for (from, item) in items.iter_mut().enumerate() {
            for edit in std::mem::take(&mut item.proposal.elsewhere) {
                match self.place(&edit, file, &follows) {
                    Ok((file, line)) => follows.push(Follow { edit, from, file, line, seg: None, verdict: Verdict::Open }),
                    Err(why) => {
                        let wanted = if edit.why.is_empty() { String::new() } else { format!(" It was meant to: {}", edit.why) };
                        item.proposal.notes.push(format!("A change proposed in {} could not be placed: {why}.{wanted}", edit.path));
                    }
                }
            }
        }
        let mut order: Vec<Slot> = Vec::new();
        for at in 0..items.len() {
            order.push(Slot::Block(at));
            order.extend(follows.iter().enumerate().filter(|(_, follow)| follow.from == at).map(|(at, _)| Slot::Follow(at)));
        }
        self.current = file;
        self.pick = None;
        let sheet = self.files[file].sheet_mut().expect("le fichier est ouvert");
        let before = (sheet.doc.snapshot(), sheet.row, sheet.col);
        // Un seul pas à défaire pour tout l'examen, dans chaque fichier.
        sheet.record();
        let mut beside: Vec<Before> = Vec::new();
        for follow in &follows {
            if beside.iter().any(|before| before.file == follow.file) {
                continue;
            }
            let Some(sheet) = self.files[follow.file].sheet_mut() else { continue };
            beside.push(Before { file: follow.file, segs: sheet.doc.snapshot(), row: sheet.row, col: sheet.col, dirty: sheet.dirty, staged: sheet.staged });
            sheet.record();
        }
        self.review = Some(Review { items, follows, order, at: 0, file, before, beside, opened_from, explain: false });
        self.show();
        if got < segs.len() {
            self.flash.set(format!("{got} of {} conflicts got a proposal", segs.len()));
        }
    }

    /// Où se fait une modification demandée ailleurs : son fichier, ouvert à
    /// côté des conflits, et le rang de sa première ligne dans son résultat.
    /// L'erreur dit pourquoi elle ne s'y place pas.
    fn place(&mut self, edit: &Elsewhere, conflicted: usize, placed: &[Follow]) -> Result<(usize, usize), String> {
        let file = self.beside_file(&edit.path)?;
        if file == conflicted || !self.files[file].beside {
            return Err("that file is in conflict itself, and is resolved in its own blocks".to_string());
        }
        // Ouvert avant, puis relu : il se lit maintenant.
        if matches!(self.files[file].state, FileState::Unread) {
            let (current, flash) = (self.current, self.flash.text().map(str::to_string));
            self.current = file;
            self.read_current();
            self.current = current;
            if let Some(flash) = flash {
                self.flash.set(flash);
            }
        }
        let sheet = match &self.files[file].state {
            FileState::Open(sheet) => sheet,
            FileState::Refused(why) => return Err(why.clone()),
            FileState::Unread => return Err("the file could not be read".to_string()),
        };
        let lines: Vec<&str> = sheet.doc.lines().collect();
        let line = match edit.find(&lines) {
            Ok(line) => line,
            Err(0) => return Err("the lines it replaces are not in the file as it is open here".to_string()),
            Err(times) => return Err(format!("the lines it replaces are there {times} times")),
        };
        let crosses = |other: &Follow| other.file == file && other.line < line + edit.old.len() && line < other.line + other.edit.old.len();
        if placed.iter().any(crosses) {
            return Err("it crosses another change of the same proposal".to_string());
        }
        Ok((file, line))
    }

    /// Pose dans les résultats ce que l'examen en est : on repart de ceux
    /// d'avant, et tout ce qui n'est pas refusé y remet ses lignes. Puis on se
    /// rend à ce qu'on regarde, dans son fichier.
    fn show(&mut self) {
        let (mode, page) = (self.mode, self.page);
        let Some(review) = &mut self.review else { return };
        let before = review.before.0.clone();
        // Par la fin : un bloc réglé ne décale jamais ceux qui le précèdent.
        let mut placed: Vec<(usize, Vec<String>)> = review
            .items
            .iter()
            .filter(|item| item.verdict != Verdict::Refused)
            .map(|item| (item.seg, item.proposal.lines(item.idea).to_vec()))
            .collect();
        placed.sort_by_key(|(seg, _)| std::cmp::Reverse(*seg));
        let Some(sheet) = self.files.get_mut(review.file).and_then(File::sheet_mut) else { return };
        sheet.doc.restore(before);
        for (seg, lines) in placed {
            sheet.doc.resolve(seg, lines);
        }
        sheet.changed(0);
        sheet.settle(mode);
        // Ailleurs : du haut vers le bas, chaque modification décalant celles
        // qui la suivent de ce qu'elle ajoute ou retire.
        for before in &review.beside {
            let Some(sheet) = self.files.get_mut(before.file).and_then(File::sheet_mut) else { continue };
            sheet.doc.restore(before.segs.clone());
            let mut here: Vec<usize> = (0..review.follows.len()).filter(|at| review.follows[*at].file == before.file).collect();
            here.sort_by_key(|at| review.follows[*at].line);
            let (mut shift, mut any) = (0isize, false);
            for at in here {
                let follow = &mut review.follows[at];
                follow.seg = None;
                if follow.verdict == Verdict::Refused {
                    continue;
                }
                let line = (follow.line as isize + shift) as usize;
                follow.seg = sheet.doc.replace(line, follow.edit.old.len(), follow.edit.new.clone());
                shift += follow.edit.new.len() as isize - follow.edit.old.len() as isize;
                any = true;
            }
            match any {
                true => sheet.changed(0),
                // Rien n'y reste : le fichier est tel qu'avant l'examen.
                false => {
                    sheet.changed(0);
                    (sheet.dirty, sheet.staged) = (before.dirty, before.staged);
                    (sheet.row, sheet.col) = (before.row, before.col);
                }
            }
            sheet.settle(mode);
            sheet.keep_column();
        }
        // On se rend à ce qu'on regarde.
        let (file, seg) = match review.slot() {
            Slot::Block(at) => (review.file, Some(review.items[at].seg)),
            Slot::Follow(at) => (review.follows[at].file, review.follows[at].seg),
        };
        self.current = file;
        let Some(sheet) = self.files.get_mut(file).and_then(File::sheet_mut) else { return };
        if let Some(seg) = seg {
            (sheet.row, sheet.col) = (sheet.doc.seg_row(seg), 0);
        }
        sheet.settle(mode);
        sheet.keep_column();
        sheet.reveal(page);
    }

    /// `Tab` : l'idée suivante de la proposition qu'on regarde, celle de tête comprise.
    fn other_idea(&mut self, delta: isize) {
        let Some(review) = &mut self.review else { return };
        // Les idées sont celles d'un bloc : ce qu'il demande ailleurs n'en a pas.
        let Slot::Block(here) = review.slot() else {
            self.flash.set("The other ideas are those of the block: n N go back to it");
            return;
        };
        let count = review.count() as isize;
        if count < 2 {
            self.flash.set("The model offered no other idea");
            return;
        }
        let at = review.item().idea.map_or(0, |at| at as isize + 1);
        let next = (at + delta).rem_euclid(count);
        review.items[here].idea = (next > 0).then(|| (next - 1) as usize);
        review.explain = false;
        self.show();
        let said = match &self.review {
            Some(review) => match review.item().proposal.ideas.get(review.item().idea.unwrap_or(usize::MAX)) {
                Some(idea) => format!("{} · {}/{}", idea.label, review.rank(), review.count()),
                None => format!("The model's own proposal · 1/{}", review.count()),
            },
            None => String::new(),
        };
        self.flash.set(said);
    }

    /// `n` / `N` pendant l'examen : autre chose qui est encore à juger.
    fn judge(&mut self, delta: isize) {
        let Some(review) = &mut self.review else { return };
        match review.next_open(delta) {
            Some(at) if at != review.at => {
                review.at = at;
                review.explain = false;
                self.show();
            }
            _ => self.flash.set("No other proposal to judge"),
        }
    }

    /// `Entrée` : la proposition qu'on regarde reste, comme une modification de
    /// plus — `u` défait l'examen entier.
    fn accept(&mut self) {
        self.decide(Verdict::Kept);
    }

    /// `Alt+Entrée` : toutes celles qui attendent restent.
    fn accept_all(&mut self) {
        let Some(review) = &mut self.review else { return };
        review.settle_all(Verdict::Kept);
        self.close_review();
    }

    /// `Échap` : renonce à la demande en cours, ou rend au bloc qu'on regarde
    /// le résultat d'avant sa proposition.
    fn refuse(&mut self) {
        if let Some(pending) = self.pending.take() {
            self.flash.set(format!("Gave up asking {}", pending.ask.model));
            // Ce qu'il avait fait jusque-là reste lisible.
            let mut journal = pending.ask.into_journal();
            journal.push(ai::Entry::Ended("given up".to_string()));
            self.journal = Some(journal);
            return;
        }
        self.decide(Verdict::Refused);
    }

    /// Refuse tout ce qui attend encore : une nouvelle demande repart de là.
    fn refuse_all(&mut self) {
        let Some(review) = &mut self.review else { return };
        review.settle_all(Verdict::Refused);
        self.leave_proposals();
        self.close_review();
    }

    /// Avant de retirer des propositions du résultat, garde un pas : `u` les
    /// ramène si l'on change d'avis.
    fn leave_proposals(&mut self) {
        let Some(file) = self.review.as_ref().map(Review::shown_file) else { return };
        if let Some(sheet) = self.files.get_mut(file).and_then(File::sheet_mut) {
            sheet.record();
        }
        self.show();
    }

    /// Tranche ce qu'on regarde, puis passe à la suite ; à la fin, l'examen se
    /// referme.
    fn decide(&mut self, verdict: Verdict) {
        let Some(review) = &mut self.review else { return };
        let slot = review.slot();
        review.set(slot, verdict);
        // Refuser les lignes d'un bloc, c'est refuser ce qu'elles demandaient
        // ailleurs : la modification n'a plus de raison d'être.
        if let (Slot::Block(from), Verdict::Refused) = (slot, verdict) {
            for follow in review.follows.iter_mut().filter(|follow| follow.from == from && follow.verdict == Verdict::Open) {
                follow.verdict = Verdict::Refused;
            }
        }
        review.explain = false;
        let next = review.next_open(1);
        if verdict == Verdict::Refused {
            self.leave_proposals();
        }
        match next {
            Some(at) => {
                // Ce qui vient : un autre bloc, ce que celui-ci demande
                // ailleurs, ou une modification restée en attente.
                let (elsewhere, its_own) = self.review.as_mut().map_or((false, false), |review| {
                    review.at = at;
                    let from = review.follow().map(|follow| Slot::Block(follow.from));
                    (from.is_some(), from == Some(slot))
                });
                self.show();
                self.flash.set(match (verdict, elsewhere, its_own) {
                    (Verdict::Refused, false, _) => "Proposal refused · here is the next one",
                    (_, false, _) => "Proposal kept · here is the next one",
                    (Verdict::Refused, true, _) => "Refused · next, a change asked elsewhere",
                    (_, true, true) => "Kept · here is what it asks elsewhere",
                    (_, true, false) => "Kept · next, a change asked elsewhere",
                });
            }
            None => self.close_review(),
        }
    }

    /// L'examen est fini : dit ce qu'il en reste.
    fn close_review(&mut self) {
        // Les résultats suivent ce qui vient d'être tranché, d'un coup ou non.
        self.show();
        let Some(review) = self.review.take() else { return };
        let kept = review.items.iter().filter(|item| item.verdict == Verdict::Kept).count();
        let refused = review.items.len() - kept;
        let mut said = match (review.items.len(), kept, refused) {
            (1, 1, _) => "Proposal kept".to_string(),
            (1, ..) => "Proposal refused".to_string(),
            (_, kept, 0) => format!("{kept} proposals kept"),
            (_, 0, refused) => format!("{refused} proposals refused"),
            (_, kept, refused) => format!("{kept} kept, {refused} refused"),
        };
        // Ce qui a été gardé ailleurs attend d'être écrit ; ce qui a été refusé
        // alors que son bloc est gardé reste dû, et le résultat s'en souvient.
        let of_kept = |follow: &&Follow| review.items[follow.from].verdict == Verdict::Kept;
        let mut changed: Vec<String> = review.follows.iter().filter(|follow| follow.verdict == Verdict::Kept).map(|follow| follow.edit.path.clone()).collect();
        let mut owed: Vec<String> = review.follows.iter().filter(of_kept).filter(|follow| follow.verdict == Verdict::Refused).map(|follow| follow.edit.path.clone()).collect();
        for paths in [&mut changed, &mut owed] {
            paths.sort();
            paths.dedup();
        }
        if !changed.is_empty() {
            said = format!("{said} · changed too, not saved yet: {}", changed.join(", "));
        }
        if !owed.is_empty() {
            said = format!("{said} · not changed: {} (f opens it)", owed.join(", "));
        }
        // Un fichier ouvert pour l'examen et où rien n'est resté se referme :
        // il n'a plus rien à montrer. Par la fin, pour ne déplacer personne.
        for at in (review.opened_from..self.files.len()).rev() {
            let untouched = self.files[at].sheet().is_none_or(|sheet| !(sheet.dirty || sheet.saved || sheet.staged));
            let kept_there = review.follows.iter().any(|follow| follow.file == at && follow.verdict == Verdict::Kept);
            if self.files[at].beside && untouched && !kept_there {
                self.files.remove(at);
            }
        }
        // On revient au fichier du conflit ; le curseur d'avant, quand rien n'est resté.
        let mode = self.mode;
        self.current = review.file;
        if let Some(sheet) = self.files.get_mut(review.file).and_then(File::sheet_mut) {
            sheet.owed = owed;
            if kept == 0 {
                (sheet.row, sheet.col) = (review.before.1, review.before.2);
                sheet.settle(mode);
            } else if changed.is_empty() && sheet.owed.is_empty() {
                said = format!("{said} · {}", Self::left_to_do(sheet));
            }
        }
        self.flash.set(said);
    }

    fn open_find(&mut self) {
        self.leave_insert();
        self.asking = Asking::Find;
        let Some(sheet) = self.sheet_mut() else { return };
        self.before_find = Some((sheet.row, sheet.col, sheet.top, sheet.x, sheet.find.take()));
        self.prompt = Some(String::new());
    }

    /// La saisie change : la recherche repart d'où était le curseur, et va à la
    /// première occurrence qui suit.
    fn find_live(&mut self) {
        let page = self.page;
        let Some(query) = self.prompt.clone() else { return };
        let Some(&(row, col, top, x, _)) = self.before_find.as_ref() else { return };
        let Some(sheet) = self.sheet_mut() else { return };
        (sheet.row, sheet.col, sheet.top, sheet.x) = (row, col, top, x);
        let hits = sheet.search(&query);
        let from = sheet.cursor_place();
        let current = hits.iter().position(|hit| (hit.line, hit.start) >= from).or((!hits.is_empty()).then_some(0));
        sheet.find = (!query.is_empty()).then_some(Find { query, hits, current });
        sheet.go_to_hit(page);
    }

    /// Fin de la saisie. `keep` garde la recherche si elle a trouvé quelque chose ;
    /// sinon le curseur revient où il était, et l'annulation rend la recherche d'avant.
    fn close_find(&mut self, keep: bool) {
        self.prompt = None;
        let Some((row, col, top, x, find)) = self.before_find.take() else { return };
        let Some(sheet) = self.sheet_mut() else { return };
        if keep && sheet.find.as_ref().is_some_and(|find| !find.hits.is_empty()) {
            return;
        }
        (sheet.row, sheet.col, sheet.top, sheet.x) = (row, col, top, x);
        sheet.find = find.filter(|_| !keep);
    }

    /// `n` / `N` pendant une recherche : l'occurrence qui suit ou précède le
    /// curseur, en boucle. Faux quand aucune recherche n'est en place.
    fn find_step(&mut self, delta: isize) -> bool {
        let page = self.page;
        let Some(sheet) = self.sheet_mut() else { return false };
        let from = sheet.cursor_place();
        let Some(find) = &mut sheet.find else { return false };
        if find.hits.is_empty() {
            self.flash.set("No match");
            return true;
        }
        let last = find.hits.len() - 1;
        find.current = Some(if delta > 0 {
            find.hits.iter().position(|hit| (hit.line, hit.start) > from).unwrap_or(0)
        } else {
            find.hits.iter().rposition(|hit| (hit.line, hit.start) < from).unwrap_or(last)
        });
        sheet.go_to_hit(page);
        true
    }

    /// Recherche à montrer en bas de l'écran : son texte, si elle est en cours de
    /// saisie, le rang de l'occurrence courante et leur nombre.
    pub fn shown_find(&self) -> Option<(&str, bool, Option<usize>, usize)> {
        let find = self.sheet().and_then(|sheet| sheet.find.as_ref());
        let state = (find.and_then(|find| find.current), find.map_or(0, |find| find.hits.len()));
        match self.prompt.as_ref().filter(|_| self.asking == Asking::Find) {
            Some(query) => Some((query, true, state.0, state.1)),
            None => find.map(|find| (find.query.as_str(), false, state.0, state.1)),
        }
    }

    /// Clic : sur une flèche, le côté est pris ; dans le résultat, le curseur s'y
    /// pose ; sur l'en-tête, le chemin du dossier ou l'URL du dépôt sont copiés.
    fn click(&mut self, at: Position) {
        let hit = self.hit.clone();
        let copied = if hit.folder.is_some_and(|area| area.contains(at)) {
            Some(self.repo.root.display().to_string())
        } else if hit.remote.is_some_and(|area| area.contains(at)) {
            self.repo.remote_url.clone()
        } else {
            None
        };
        if let Some(text) = copied {
            let told = self.clipboard.copy_and_tell(&text);
            return self.flash.set(told);
        }
        if !hit.body.contains(at) {
            return;
        }
        let Some(&(row, part)) = hit.lines.get((at.y - hit.body.y) as usize) else { return };
        let (mode, beside) = (self.mode, self.beside());
        let Some(sheet) = self.sheet_mut() else { return };
        let seg = sheet.doc.at_row(row).seg;
        let side = match at.x {
            x if x == hit.left_gutter => Some(Side::Left),
            x if x == hit.right_gutter => Some(Side::Right),
            _ => None,
        };
        if let Some(side) = side {
            // À côté des conflits, la flèche remet nos lignes partout où le
            // fichier en diffère, retouche comprise.
            let takes = sheet.doc.segs.get(seg).is_some_and(|segment| match beside {
                true => side == Side::Left && segment.kind != Kind::Equal,
                false => segment.changed(side),
            });
            if takes {
                self.take(seg, side);
            }
            return;
        }
        sheet.row = row;
        if (hit.code.0..hit.code.1).contains(&at.x) {
            let room = (hit.code.1 - hit.code.0) as usize;
            let skip = if hit.wrap { part * room } else { sheet.x };
            sheet.col = edit::col_at(sheet.line().unwrap_or(""), skip + (at.x - hit.code.0) as usize);
        }
        sheet.settle(mode);
        sheet.keep_column();
    }
}

/// Un message d'erreur tient sur la ligne d'état : sa première ligne, coupée.
fn trim(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    match line.chars().count() > 110 {
        true => format!("{}…", line.chars().take(109).collect::<String>()),
        false => line.to_string(),
    }
}
