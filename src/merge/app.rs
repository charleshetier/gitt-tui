//! État de `gitmerge` : les fichiers en conflit, celui qu'on règle, le curseur
//! dans son résultat, et ce que chaque action y change.

use anyhow::Result;
use ratatui::layout::{Position, Rect};

use crate::ai::brief::{self, Conflict};
use crate::ai::{Ask, Proposal};
use crate::kit::edit::{self, Edit, Entry, Keys, Mode};
use crate::kit::find::Needle;
use crate::kit::git::Repo;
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
    /// Teintes des trois colonnes : la nôtre, le résultat, celle qui arrive.
    pub tints: [Tinter; 3],
    pub find: Option<Find>,
}

impl Sheet {
    fn new(versions: &Versions, path: &str, syntax: bool) -> Sheet {
        let mut doc = Doc::new(&versions.base, &versions.ours, &versions.theirs);
        doc.crlf |= versions.crlf;
        let tinter = || Tinter::new(syntax.then_some(path));
        // Le curseur va au premier conflit, ou au premier changement.
        let first = doc.segs.iter().position(|seg| seg.pending()).or_else(|| doc.segs.iter().position(|seg| seg.kind != Kind::Equal));
        let row = first.map_or(0, |seg| doc.seg_row(seg));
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

/// Fichier en conflit, lu quand on y arrive.
pub struct File {
    pub entry: Unmerged,
    pub state: FileState,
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// `q`, `Ctrl+C` : quitter, après confirmation s'il reste des résultats non écrits.
    Quit,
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
    /// `Tab` / `Maj+Tab` : fichier en conflit suivant ou précédent.
    File(isize),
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
    /// `Alt+M` : demander une proposition au modèle ; avec `Maj`, une consigne de plus.
    Propose { note: bool },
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
    /// Fichier et bloc d'alors : le curseur a pu bouger depuis.
    pub file: usize,
    pub seg: usize,
}

/// Une proposition à l'examen. Elle est déjà dans le résultat, en violet, mais
/// rien n'est décidé : `Entrée` la garde, `Échap` remet le résultat d'avant.
pub struct Review {
    pub proposal: Proposal,
    /// L'idée retenue parmi les autres ; aucune, c'est la proposition de tête.
    pub idea: Option<usize>,
    pub file: usize,
    pub seg: usize,
    /// Le résultat d'avant, pour pouvoir refuser.
    before: (Snapshot, usize, usize),
    /// Le panneau des raisons est ouvert.
    pub explain: bool,
}

impl Review {
    /// Les idées, la proposition de tête comprise : ce que `Tab` fait défiler.
    pub fn count(&self) -> usize {
        self.proposal.ideas.len() + 1
    }

    /// Rang de l'idée retenue, de 1 à `count`.
    pub fn rank(&self) -> usize {
        self.idea.map_or(0, |at| at + 1) + 1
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
}

pub struct App {
    pub repo: Repo,
    pub plain: bool,
    pub syntax: bool,
    pub files: Vec<File>,
    pub current: usize,
    /// Nom de notre côté, et ce qui arrive.
    pub ours: String,
    pub incoming: Incoming,
    pub mode: Mode,
    pub keys: Keys,
    pub wrap: bool,
    pub help: bool,
    /// Recherche ou consigne en cours de saisie.
    pub prompt: Option<String>,
    pub asking: Asking,
    /// Sélection en cours dans le résultat.
    pub pick: Option<Pick>,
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
            ours: git::ours_name(&repo.head),
            incoming: git::incoming(&repo.root),
            repo,
            plain,
            syntax,
            files: files.into_iter().map(|entry| File { entry, state: FileState::Unread }).collect(),
            current: 0,
            mode: Mode::Normal,
            keys: Keys::default(),
            wrap: false,
            help: false,
            prompt: None,
            asking: Asking::Find,
            pick: None,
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
        // La demande au modèle avance dans son fil : on regarde où elle en est,
        // sans jamais attendre.
        if let Some(pending) = &mut self.pending {
            match pending.ask.poll() {
                Some(answer) => {
                    let Some(pending) = self.pending.take() else { return dirty };
                    match answer {
                        Ok(proposal) => self.open_review(pending.file, pending.seg, proposal),
                        Err(why) => self.flash.set(trim(&why)),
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
        self.flash.is_shown() || self.pending.is_some()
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
            file.state = match git::versions(&root, &file.entry) {
                Ok(versions) => FileState::Open(Box::new(Sheet::new(&versions, &file.entry.path, syntax))),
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
            // Copier une ligne ne change rien ; le reste de l'édition, si.
            Action::Edit(Edit::YankLine) => false,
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
        // Une question attend sa réponse : toute autre touche l'annule.
        if let Some(confirm) = self.confirm.take() {
            match (action, confirm) {
                (Action::Answer(true), Confirm::Quit) => self.should_quit = true,
                (Action::Answer(true), Confirm::Reload) => self.reload(),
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
            Action::Change(delta) => self.jump(delta, false),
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
            Action::Propose { note } => match note {
                true => self.open_note(),
                false => self.propose(None),
            },
            Action::Accept => self.accept(),
            Action::Refuse => self.refuse(),
            Action::Explain => {
                if let Some(review) = &mut self.review {
                    review.explain = !review.explain;
                }
            }
            Action::Idea(delta) => self.other_idea(delta),
            Action::PromptKey(c) => {
                let live = self.asking == Asking::Find;
                if let Some(query) = &mut self.prompt {
                    query.push(c);
                    if live {
                        self.find_live();
                    }
                }
            }
            Action::PromptBackspace => {
                let live = self.asking == Asking::Find;
                if let Some(query) = &mut self.prompt {
                    query.pop();
                    if live {
                        self.find_live();
                    }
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
                    self.propose(note);
                }
            },
            Action::PromptCancel => match self.asking {
                Asking::Find => self.close_find(false),
                Asking::Note => self.prompt = None,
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

    fn back(&mut self) {
        if self.help {
            self.help = false;
        } else if let Some(sheet) = self.sheet_mut() {
            sheet.find = None;
        }
    }

    /// Applique une commande d'édition au résultat.
    fn edit(&mut self, edit: Edit) {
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
        let mode = self.mode;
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
        let name = if side == Side::Left { "ours" } else { "theirs" };
        let mut said = if added { format!("Added {name} below") } else { format!("Took {name}") };
        if conflict {
            said = format!("{said} · {}", Self::left_to_do(sheet));
        }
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
        let Some(sheet) = self.sheet_mut() else { return };
        let here = sheet.pos().seg;
        let segs: Vec<usize> = if all { (0..sheet.doc.segs.len()).collect() } else { vec![here] };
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
            self.flash.set(if delta > 0 { "Last conflicted file" } else { "First conflicted file" });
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
        let Some(sheet) = self.sheet() else { return };
        match sheet.unresolved() {
            0 => {}
            1 => return self.flash.set("1 conflict left: take a side, or Space keeps the result as it is"),
            n => return self.flash.set(format!("{n} conflicts left: take a side, or Space keeps the result as it is")),
        }
        if (sheet.dirty || !sheet.saved) && !self.write() {
            return;
        }
        let Some(path) = self.file().map(|file| file.entry.path.clone()) else { return };
        if let Err(err) = git::stage(&self.repo.root, &path) {
            return self.flash.set(format!("git add: {err:#}"));
        }
        self.with_sheet(|sheet| sheet.staged = true);
        // Au fichier suivant qui reste à régler, s'il y en a un.
        let count = self.files.len();
        let next = (1..count).map(|step| (self.current + step) % count).find(|&file| !self.files[file].staged());
        match next {
            Some(file) => {
                let left = self.files.iter().filter(|file| !file.staged()).count();
                self.leave_insert();
                self.current = file;
                self.read_current();
                self.flash.set(format!("Staged {path} · {left} file{} left", if left == 1 { "" } else { "s" }));
            }
            None => self.flash.set(format!("Staged {path} · every conflict is resolved: {}", self.incoming.conclusion())),
        }
    }

    /// Relit les fichiers en conflit : les résultats non écrits sont perdus.
    fn reload(&mut self) {
        let path = self.file().map(|file| file.entry.path.clone());
        match git::unmerged(&self.repo.root) {
            Ok(files) => {
                self.files = files.into_iter().map(|entry| File { entry, state: FileState::Unread }).collect();
                self.current = self.files.iter().position(|file| Some(&file.entry.path) == path.as_ref()).unwrap_or(0);
                self.incoming = git::incoming(&self.repo.root);
                (self.mode, self.prompt, self.before_find) = (Mode::Normal, None, None);
                self.keys.clear();
                self.read_current();
                self.flash.set(match self.files.len() {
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

    /// `Alt+Maj+M` : une consigne de plus pour le modèle, avant de demander.
    fn open_note(&mut self) {
        self.leave_insert();
        self.asking = Asking::Note;
        self.prompt = Some(String::new());
    }

    /// `Alt+M` : demande au modèle une résolution du conflit sous le curseur. La
    /// demande part dans un fil : la fusion reste utilisable pendant ce temps.
    fn propose(&mut self, note: Option<String>) {
        if self.pending.is_some() {
            self.flash.set("The model is already working; Esc gives it up");
            return;
        }
        self.leave_insert();
        // Redemander après une proposition, c'est la refuser : on repart du
        // résultat d'avant, sinon la suivante s'ajouterait par-dessus.
        if self.review.is_some() {
            self.refuse();
        }
        let Some(conflict) = self.conflict() else { return };
        let seg = self.sheet().map_or(0, |sheet| sheet.pos().seg);
        match Ask::new(conflict, note) {
            Ok(ask) => self.pending = Some(Pending { ask, file: self.current, seg }),
            Err(why) => self.flash.set(trim(&why)),
        }
    }

    /// Le conflit sous le curseur, tel que le modèle le recevra.
    fn conflict(&mut self) -> Option<Conflict> {
        let (root, repo) = (self.repo.root.clone(), self.repo.name.clone());
        let (operation, theirs, ours) = (self.incoming.operation.to_string(), self.incoming.name.clone(), self.ours.clone());
        let path = self.file().map(|file| file.entry.path.clone());
        let Some(sheet) = self.sheet() else {
            self.flash.set("No file open here");
            return None;
        };
        let seg = sheet.pos().seg;
        let segment: &Segment = sheet.doc.segs.get(seg)?;
        if segment.kind != Kind::Conflict {
            self.flash.set("No conflict under the cursor: Alt+M asks about a conflict");
            return None;
        }
        // Le bloc dans ses trois versions, et le résultat autour de lui.
        let lines: Vec<String> = sheet.doc.lines().map(str::to_string).collect();
        let start = sheet.doc.line_number(Pos { seg, line: 0 });
        let (before, after) = brief::around(&lines, start.min(lines.len()), start + segment.lines.len());
        Some(Conflict {
            root,
            repo,
            path: path?,
            operation,
            ours,
            theirs,
            line: start + 1,
            base: segment.base.clone(),
            our_lines: sheet.doc.ours[segment.left.clone()].to_vec(),
            their_lines: sheet.doc.theirs[segment.right.clone()].to_vec(),
            before,
            after,
        })
    }

    /// Fait comme si le modèle travaillait sur un bloc, pour les tests et les
    /// captures : l'attente se regarde sans fournisseur.
    #[cfg(test)]
    pub(crate) fn waiting_on(&mut self, seg: usize) {
        self.pending = Some(Pending { ask: Ask::waiting(), file: self.current, seg });
    }

    /// La proposition arrive : elle entre dans le résultat, et attend son sort.
    /// `file` et `seg` sont ceux d'alors : le curseur a pu bouger entre-temps.
    pub(crate) fn open_review(&mut self, file: usize, seg: usize, proposal: Proposal) {
        let fits = self.files.get(file).and_then(File::sheet).is_some_and(|sheet| seg < sheet.doc.segs.len());
        if !fits {
            self.flash.set("The file changed while the model was working; ask again");
            return;
        }
        self.current = file;
        let sheet = self.files[file].sheet_mut().expect("le fichier est ouvert");
        let before = (sheet.doc.snapshot(), sheet.row, sheet.col);
        self.review = Some(Review { proposal, idea: None, file, seg, before, explain: false });
        self.show_idea();
    }

    /// Pose dans le résultat les lignes de l'idée retenue, à la place de ce qui
    /// y était : on repart toujours du résultat d'avant la proposition.
    fn show_idea(&mut self) {
        let mode = self.mode;
        let Some(review) = &self.review else { return };
        let (seg, file) = (review.seg, review.file);
        let lines = review.proposal.lines(review.idea).to_vec();
        let before = review.before.0.clone();
        let Some(sheet) = self.files.get_mut(file).and_then(File::sheet_mut) else { return };
        sheet.record();
        sheet.doc.restore(before);
        let number = sheet.doc.line_number(Pos { seg, line: 0 });
        let row = sheet.doc.seg_row(seg);
        sheet.doc.resolve(seg, lines);
        (sheet.row, sheet.col) = (row, 0);
        sheet.changed(number);
        sheet.settle(mode);
        sheet.keep_column();
    }

    /// `Tab` : l'idée suivante, la proposition de tête comprise.
    fn other_idea(&mut self, delta: isize) {
        let Some(review) = &mut self.review else { return };
        let count = review.count() as isize;
        if count < 2 {
            self.flash.set("The model offered no other idea");
            return;
        }
        let at = review.idea.map_or(0, |at| at as isize + 1);
        let next = (at + delta).rem_euclid(count);
        review.idea = (next > 0).then(|| (next - 1) as usize);
        review.explain = false;
        self.show_idea();
        let said = match &self.review {
            Some(review) => match review.proposal.ideas.get(review.idea.unwrap_or(usize::MAX)) {
                Some(idea) => format!("{} · {}/{}", idea.label, review.rank(), review.count()),
                None => format!("The model's own proposal · 1/{}", review.count()),
            },
            None => String::new(),
        };
        self.flash.set(said);
    }

    /// `Entrée` : la proposition reste, comme une modification de plus — `u` la défait.
    fn accept(&mut self) {
        let Some(review) = self.review.take() else { return };
        let left = self.files.get(review.file).and_then(File::sheet).map(Self::left_to_do);
        let said = match left {
            Some(left) => format!("Proposal kept · {left}"),
            None => "Proposal kept".to_string(),
        };
        self.flash.set(said);
    }

    /// `Échap` : renonce à la demande en cours, ou remet le résultat d'avant la
    /// proposition.
    fn refuse(&mut self) {
        if let Some(pending) = self.pending.take() {
            self.flash.set(format!("Gave up asking {}", pending.ask.model));
            return;
        }
        let Some(review) = self.review.take() else { return };
        let mode = self.mode;
        let (snapshot, row, col) = review.before;
        let Some(sheet) = self.files.get_mut(review.file).and_then(File::sheet_mut) else { return };
        sheet.record();
        sheet.doc.restore(snapshot);
        (sheet.row, sheet.col) = (row, col);
        sheet.changed(0);
        sheet.settle(mode);
        self.flash.set("Proposal refused");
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
        let mode = self.mode;
        let Some(sheet) = self.sheet_mut() else { return };
        let seg = sheet.doc.at_row(row).seg;
        let side = match at.x {
            x if x == hit.left_gutter => Some(Side::Left),
            x if x == hit.right_gutter => Some(Side::Right),
            _ => None,
        };
        if let Some(side) = side {
            if sheet.doc.segs.get(seg).is_some_and(|segment| segment.changed(side)) {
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
