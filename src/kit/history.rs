//! L'historique d'un fichier, ou des seules lignes d'un bloc : qui y a touché,
//! quand, pourquoi, et ce que chaque commit y a changé. Un panneau commun aux
//! trois outils, qu'on ouvre par-dessus ce qu'on regarde et qu'on referme en
//! retrouvant sa place.
//!
//! Un côté suffit hors d'une fusion. Dans un conflit il y en a deux, chacun
//! remonté jusqu'à l'ancêtre commun : c'est ce qui dit ce que chaque branche a
//! voulu faire du même endroit.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

use crate::kit::edit::shown;
use crate::kit::git::output;
use crate::kit::notice::Clipboard;
use crate::kit::paint::{ACCENT, DIM, MenuRow, PANEL_BG, SEL_BG, TONES, draw_panel, draw_rows, put, put_right, relative, tail, width};

/// Au-delà, l'historique est coupé : on cherche un contexte, pas une archive.
const MOST: usize = 100;

/// Séparateurs de la sortie de git : aucun texte de commit n'en contient.
const RECORD: char = '\u{1e}';
const FIELD: char = '\u{1f}';
const END: char = '\u{1d}';

/// Un commit de l'historique, avec ce qu'il a changé à l'endroit regardé.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Commit {
    pub hex: String,
    pub short: String,
    pub author: String,
    pub mail: String,
    pub time: i64,
    /// La date, écrite comme git l'écrit : `2026-12-02 12:11:03 +0100`.
    pub date: String,
    /// Le message entier, sujet compris.
    pub message: String,
    /// Le diff, sans ses en-têtes : les blocs `@@` et leurs lignes.
    pub patch: Vec<String>,
}

impl Commit {
    pub fn subject(&self) -> &str {
        self.message.lines().next().unwrap_or_default()
    }
}

/// Des lignes d'un fichier, comptées de 1, bornes comprises.
pub type Lines = (usize, usize);

/// Un côté à remonter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Side {
    pub title: String,
    /// D'où l'on remonte : `HEAD`, `MERGE_HEAD`, un hash.
    pub tip: String,
    /// L'autre côté d'une fusion : on s'arrête alors à l'ancêtre commun.
    pub since: Option<String>,
    /// Les lignes du bloc dans le fichier tel qu'il est à `tip`. Sans elles, ce
    /// côté n'a que l'historique du fichier.
    pub lines: Option<Lines>,
}

/// Ce qu'on a trouvé d'un côté.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Section {
    pub title: String,
    pub commits: Vec<Commit>,
    /// Ce qu'il faut savoir de cette liste : vide, coupée, ou pourquoi elle
    /// porte sur le fichier quand on demandait le bloc.
    pub note: Option<String>,
}

/// Ce dont on lit l'historique.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    File,
    Block,
}

/// Ce qu'une touche a donné, pour l'outil qui tient le panneau.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    Close,
    /// `Entrée` sur un commit, dans un outil qui sait y aller.
    Open(String),
    /// Quelque chose à dire dans la ligne de message.
    Said(String),
}

pub struct History {
    root: PathBuf,
    pub path: String,
    sides: Vec<Side>,
    pub scope: Scope,
    /// Ce qui est chargé pour chaque portée : `Tab` ne relit pas git deux fois.
    kept: [Option<Vec<Section>>; 2],
    from: Option<Receiver<(Scope, Vec<Section>)>>,
    /// Rang du commit choisi, toutes sections confondues.
    pub sel: usize,
    /// Le commit à retrouver quand l'autre portée aura été lue.
    held: Option<String>,
    /// Lignes du détail passées au-dessus de l'écran.
    pub scroll: usize,
    /// Le détail seul, sur tout le panneau.
    pub zoom: bool,
    /// `y` attend sa suite.
    pub copying: bool,
    /// `Entrée` mène au commit ; sinon elle agrandit le détail.
    jumps: bool,
    /// Hauteur du détail au dernier dessin, pour avancer d'une page.
    page: usize,
    /// Les lignes de la liste au dernier dessin : où cliquer pour choisir.
    rows_at: Vec<(Rect, usize)>,
}

impl History {
    /// Ouvre l'historique de `path`. Il s'ouvre sur le bloc quand un côté en a
    /// les lignes, sur le fichier sinon.
    pub fn open(root: &Path, path: &str, sides: Vec<Side>, jumps: bool) -> History {
        let scope = match sides.iter().any(|side| side.lines.is_some()) {
            true => Scope::Block,
            false => Scope::File,
        };
        let mut history = History {
            root: root.to_path_buf(),
            path: path.to_string(),
            sides,
            scope,
            kept: [None, None],
            from: None,
            sel: 0,
            held: None,
            scroll: 0,
            zoom: false,
            copying: false,
            jumps,
            page: 10,
            rows_at: Vec::new(),
        };
        history.load();
        history
    }

    /// Lit git à l'écart : un `git log -L` prend son temps sur un long historique.
    fn load(&mut self) {
        let (to, from) = mpsc::channel();
        let (root, path, sides, scope) = (self.root.clone(), self.path.clone(), self.sides.clone(), self.scope);
        std::thread::spawn(move || {
            let sections = sides.iter().map(|side| read_side(&root, &path, side, scope, sides.len() > 1)).collect();
            let _ = to.send((scope, sections));
        });
        self.from = Some(from);
    }

    /// Ce qui est arrivé depuis le dernier passage ; vrai s'il faut redessiner.
    pub fn poll(&mut self) -> bool {
        let Some(from) = &self.from else { return false };
        match from.try_recv() {
            Ok((scope, sections)) => {
                self.kept[scope as usize] = Some(sections);
                self.from = None;
                self.find_held();
                true
            }
            Err(mpsc::TryRecvError::Empty) => false,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.from = None;
                true
            }
        }
    }

    /// Une lecture est en cours.
    pub fn loading(&self) -> bool {
        self.from.is_some()
    }

    /// Les sections de la portée courante, une fois lues.
    pub fn sections(&self) -> Option<&[Section]> {
        self.kept[self.scope as usize].as_deref()
    }

    /// Un des côtés a un bloc à suivre : `Tab` a deux portées entre lesquelles passer.
    pub fn has_block(&self) -> bool {
        self.sides.iter().any(|side| side.lines.is_some())
    }

    fn commits(&self) -> impl Iterator<Item = &Commit> {
        self.sections().into_iter().flatten().flat_map(|section| &section.commits)
    }

    /// Le commit choisi.
    pub fn current(&self) -> Option<&Commit> {
        self.commits().nth(self.sel)
    }

    fn select(&mut self, sel: usize) {
        let last = self.commits().count().saturating_sub(1);
        let sel = sel.min(last);
        if sel != self.sel {
            self.sel = sel;
            self.scroll = 0;
        }
    }

    /// Fait défiler le détail : la molette, ou une page.
    pub fn scroll_by(&mut self, delta: isize) {
        // Le dessin borne à ce qu'il y a à lire.
        self.scroll = self.scroll.saturating_add_signed(delta);
    }

    /// Un clic dans la liste choisit le commit, sans rien ouvrir.
    pub fn click(&mut self, column: u16, row: u16) {
        let hit = self.rows_at.iter().find(|(rect, _)| rect.contains((column, row).into())).map(|(_, index)| *index);
        if let Some(index) = hit {
            self.select(index);
        }
    }

    /// Passe du bloc au fichier, et retour. Le commit choisi reste choisi s'il
    /// est dans les deux listes.
    fn switch(&mut self) {
        if !self.has_block() || self.loading() {
            return;
        }
        self.held = self.current().map(|commit| commit.hex.clone());
        self.scope = match self.scope {
            Scope::File => Scope::Block,
            Scope::Block => Scope::File,
        };
        (self.sel, self.scroll) = (0, 0);
        match self.sections() {
            Some(_) => self.find_held(),
            None => self.load(),
        }
    }

    /// Retrouve, dans la liste qu'on vient d'afficher, le commit qu'on tenait.
    fn find_held(&mut self) {
        if let Some(hex) = self.held.take() {
            let found = self.commits().position(|commit| commit.hex == hex);
            self.sel = found.unwrap_or(0);
        }
    }

    /// Le sous-menu de `y` : les lettres sont celles de `gitlog`.
    fn copy_rows() -> Vec<MenuRow> {
        let rows = [
            ('y', "this line: the hash"),
            ('c', "commit hash"),
            ('h', "short hash"),
            ('m', "message, whole"),
            ('s', "subject"),
            ('a', "author"),
            ('d', "date"),
        ];
        rows.into_iter().map(|(key, text)| MenuRow::new(key, text, true)).collect()
    }

    fn copied(&self, key: char) -> Option<String> {
        let commit = self.current()?;
        Some(match key {
            'y' | 'c' => commit.hex.clone(),
            'h' => commit.short.clone(),
            'm' => commit.message.trim_end().to_string(),
            's' => commit.subject().to_string(),
            'a' => format!("{} <{}>", commit.author, commit.mail),
            'd' => commit.date.clone(),
            _ => return None,
        })
    }

    /// Une touche, le panneau ouvert : elles sont toutes à lui.
    pub fn key(&mut self, key: KeyEvent, clipboard: &mut Clipboard) -> Outcome {
        if self.copying {
            self.copying = false;
            let KeyCode::Char(what) = key.code else { return Outcome::Stay };
            return match self.copied(what) {
                Some(text) => Outcome::Said(clipboard.copy_and_tell(&text)),
                None => Outcome::Stay,
            };
        }
        let page = self.page.max(2) as isize - 1;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') if self.zoom => self.zoom = false,
            KeyCode::Esc | KeyCode::Char('q' | 'L') => return Outcome::Close,
            KeyCode::Char('j') | KeyCode::Down => self.select(self.sel + 1),
            KeyCode::Char('k') | KeyCode::Up => self.select(self.sel.saturating_sub(1)),
            KeyCode::Char('g') | KeyCode::Home => self.select(0),
            KeyCode::Char('G') | KeyCode::End => self.select(usize::MAX),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll_by(page),
            KeyCode::PageUp => self.scroll_by(-page),
            KeyCode::Char('d') if ctrl => self.scroll_by(page / 2 + 1),
            KeyCode::Char('u') if ctrl => self.scroll_by(-(page / 2 + 1)),
            KeyCode::Tab | KeyCode::BackTab => self.switch(),
            KeyCode::Char('y') if self.current().is_some() => self.copying = true,
            KeyCode::Enter => match (self.jumps, self.current()) {
                (true, Some(commit)) => return Outcome::Open(commit.hex.clone()),
                (false, Some(_)) => self.zoom = !self.zoom,
                (_, None) => {}
            },
            _ => {}
        }
        Outcome::Stay
    }
}

/// Lit l'historique d'un côté. `pair` : il y a un autre côté, et un historique
/// vide veut alors dire que celui-ci n'a pas touché à l'endroit.
fn read_side(root: &Path, path: &str, side: &Side, scope: Scope, pair: bool) -> Section {
    // Dans une fusion, on ne remonte que ce que ce côté a fait depuis l'ancêtre commun.
    let range = match &side.since {
        Some(other) => match output(root, &["merge-base", &side.tip, other]) {
            Ok(base) => format!("{}..{}", base.trim(), side.tip),
            Err(_) => side.tip.clone(),
        },
        None => side.tip.clone(),
    };
    let lines = side.lines.filter(|_| scope == Scope::Block);
    let format = format!("--format={RECORD}%H{FIELD}%h{FIELD}%an{FIELD}%ae{FIELD}%ct{FIELD}%ci{FIELD}%B{END}");
    let most = MOST.to_string();
    let traced;
    let args: Vec<&str> = match lines {
        // `-L` suit les lignes d'un commit à l'autre, et ne montre de chacun
        // que ce qu'il leur a fait.
        Some((first, last)) => {
            traced = format!("-L{first},{last}:{path}");
            vec!["log", "-n", &most, &format, &traced, &range]
        }
        None => vec!["log", "-n", &most, &format, "--follow", "-M", "-p", &range, "--", path],
    };
    let what = if lines.is_some() { "these lines" } else { "this file" };
    let (commits, mut note) = match output(root, &args) {
        Ok(text) => {
            let commits = parse(&text);
            let note = match commits.len() {
                0 if pair => Some(format!("No commit on this side touches {what}")),
                0 => Some(format!("No commit touches {what} yet")),
                MOST => Some(format!("The {MOST} most recent")),
                _ => None,
            };
            (commits, note)
        }
        Err(why) => (Vec::new(), Some(why.to_string().lines().next().unwrap_or("git failed").to_string())),
    };
    // Le bloc était demandé, et ce côté n'en a aucune ligne : il les a retirées,
    // ou ne les a jamais eues.
    if scope == Scope::Block && side.lines.is_none() {
        let told = "No line of the block on this side: the history of the file";
        note = Some(match note {
            Some(note) => format!("{told} · {note}"),
            None => told.to_string(),
        });
    }
    Section { title: side.title.clone(), commits, note }
}

/// Découpe la sortie de `git log` : un en-tête par commit, puis son diff.
pub(crate) fn parse(text: &str) -> Vec<Commit> {
    let mut commits = Vec::new();
    for record in text.split(RECORD).skip(1) {
        let (head, patch) = record.split_once(END).unwrap_or((record, ""));
        let mut fields = head.splitn(7, FIELD);
        let mut next = || fields.next().unwrap_or_default().to_string();
        let (hex, short, author, mail, time, date, message) = (next(), next(), next(), next(), next(), next(), next());
        commits.push(Commit {
            hex,
            short,
            author,
            mail,
            time: time.parse().unwrap_or(0),
            date,
            message: message.trim_end().to_string(),
            patch: hunks(patch),
        });
    }
    commits
}

/// Le diff sans ses en-têtes : on sait déjà de quel fichier il s'agit. Un
/// renommage, lui, est une information, et un fichier binaire aussi.
fn hunks(patch: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_hunk = false;
    for line in patch.lines() {
        if line.starts_with("diff --git ") {
            in_hunk = false;
            continue;
        }
        in_hunk |= line.starts_with("@@");
        // Hors d'un bloc, seul ce qui renseigne est gardé.
        let tells = line.starts_with("rename from ") || line.starts_with("rename to ") || line.starts_with("Binary files ");
        if in_hunk || tells {
            out.push(line.to_string());
        }
    }
    // Les lignes vides qui séparent deux commits ne sont pas du diff.
    while out.last().is_some_and(|line| line.is_empty()) {
        out.pop();
    }
    out
}

/// Le ton d'une ligne du détail.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Title,
    Plain,
    Dim,
    Hunk,
    Add,
    Del,
}

/// Coupe une ligne de code à la largeur, sans égard pour les mots : c'est du
/// code, et chaque caractère compte.
fn chop(text: &str, room: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut used = 0;
    for c in text.chars() {
        let cell = width(c.encode_utf8(&mut [0; 4])) as usize;
        if used + cell > room && used > 0 {
            out.push(String::new());
            used = 0;
        }
        out.last_mut().unwrap().push(c);
        used += cell;
    }
    out
}

/// Replie un texte aux mots.
fn fold(text: &str, room: usize) -> Vec<String> {
    let mut out = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            if !line.is_empty() && (width(&line) + 1 + width(word)) as usize > room {
                out.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        out.push(line);
    }
    out
}

/// Les paragraphes d'un message. Git les coupe vers 72 colonnes, et les
/// recouper plus court laisserait des mots seuls sur leur ligne : les lignes
/// d'un même paragraphe sont donc recollées avant d'être repliées à notre
/// largeur. Une liste, un retrait, un pied de message restent des lignes à part.
fn paragraphs(body: &str) -> Vec<String> {
    /// `Clé-Composée: valeur`, comme en pied de message.
    fn trailer(line: &str) -> bool {
        line.split_once(": ").is_some_and(|(key, _)| !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
    }
    /// Une ligne qui commence quelque chose : elle ne continue pas la précédente.
    fn opens(line: &str) -> bool {
        let numbered = line.trim_start_matches(|c: char| c.is_ascii_digit()).starts_with(['.', ')']) && line.starts_with(|c: char| c.is_ascii_digit());
        line.starts_with(char::is_whitespace) || line.starts_with(['-', '*', '+', '#', '>', '|', '`']) || numbered || trailer(line)
    }
    let mut out: Vec<String> = Vec::new();
    let mut full = false;
    for line in body.lines() {
        match out.last_mut() {
            // La ligne d'avant allait jusqu'au bord : celle-ci est sa suite.
            Some(last) if full && !line.is_empty() && !opens(line) => {
                last.push(' ');
                last.push_str(line);
            }
            _ => out.push(line.to_string()),
        }
        full = line.chars().count() >= 50 && !trailer(line);
    }
    out
}

/// Le détail d'un commit, replié à la largeur : son message, puis ce qu'il a changé.
fn detail(commit: &Commit, room: usize, now: i64) -> Vec<(Tone, String)> {
    let room = room.max(8);
    let mut lines: Vec<(Tone, String)> = Vec::new();
    let mut message = commit.message.splitn(2, '\n');
    lines.extend(fold(message.next().unwrap_or_default(), room).into_iter().map(|line| (Tone::Title, line)));
    let who = format!("{} · {} · {} · {}", commit.short, commit.author, relative(now, commit.time, true), commit.date);
    lines.extend(fold(&who, room).into_iter().map(|line| (Tone::Dim, line)));
    let body = message.next().unwrap_or_default().trim();
    if !body.is_empty() {
        lines.push((Tone::Plain, String::new()));
        for paragraph in paragraphs(body) {
            lines.extend(fold(&paragraph, room).into_iter().map(|line| (Tone::Plain, line)));
        }
    }
    lines.push((Tone::Plain, String::new()));
    if commit.patch.is_empty() {
        lines.push((Tone::Dim, "No change to show here: a merge, or a change of mode".to_string()));
    }
    for line in &commit.patch {
        let tone = match line.as_bytes().first() {
            Some(b'@') => Tone::Hunk,
            Some(b'+') => Tone::Add,
            Some(b'-') => Tone::Del,
            Some(b' ') => Tone::Plain,
            _ => Tone::Dim,
        };
        lines.extend(chop(&shown(line), room).into_iter().map(|piece| (tone, piece)));
    }
    lines
}

/// Dessine le panneau par-dessus `area`.
pub fn draw(buf: &mut Buffer, area: Rect, history: &mut History, now: i64) {
    let w = area.width.saturating_sub(4).max(20.min(area.width));
    let h = area.height.saturating_sub(2).max(5.min(area.height));
    if w < 20 || h < 5 {
        return;
    }
    let panel = Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h);
    let scope = match (history.has_block(), history.scope) {
        (false, _) => String::new(),
        (true, Scope::Block) => " · this block".to_string(),
        (true, Scope::File) => " · the file".to_string(),
    };
    let room = (w as usize).saturating_sub(16 + scope.len());
    let title = format!(" History · {}{scope} ", tail(&history.path, room as u16));
    let enter = match (history.jumps, history.zoom) {
        (true, _) => "Enter goes there",
        (false, false) => "Enter widens",
        (false, true) => "Enter narrows",
    };
    let tab = if history.has_block() { " · Tab file / block" } else { "" };
    let close = format!(" j k commits{tab} · {enter} · y copies · Esc closes ");
    let close = if width(&close) + 4 > w { " Esc closes ".to_string() } else { close };
    draw_panel(buf, panel, &title, &close);
    history.rows_at.clear();
    let inner = Rect::new(panel.x + 1, panel.y + 1, w - 2, h - 2);
    // Le texte se lit dans la teinte du terminal, pas dans celle du cadre :
    // c'est du code et de la prose, sur plusieurs écrans.
    let base = Style::new().bg(PANEL_BG).fg(Color::Reset);

    let Some(sections) = history.kept[history.scope as usize].as_deref() else {
        let told = match history.scope {
            Scope::Block => "Reading the history of these lines…",
            Scope::File => "Reading the history of the file…",
        };
        put(buf, inner.x + 1, inner.y, inner.right(), told, base.fg(DIM));
        return;
    };

    // La liste : un titre par côté quand il y en a plusieurs, ses commits, et
    // ce qu'il faut en savoir.
    enum Row<'a> {
        Blank,
        Title(&'a Section),
        Note(String),
        Commit(usize, &'a Commit),
    }
    // Côte à côte quand il y a la place, l'une sous l'autre sinon.
    let wide = inner.width >= 84;
    let list_w = if wide { (inner.width * 2 / 5).clamp(34, 56) } else { inner.width };
    let mut rows = Vec::new();
    let mut index = 0;
    for section in sections {
        if sections.len() > 1 {
            // Un blanc entre deux côtés : on voit où l'un finit.
            if !rows.is_empty() {
                rows.push(Row::Blank);
            }
            rows.push(Row::Title(section));
        }
        for commit in &section.commits {
            rows.push(Row::Commit(index, commit));
            index += 1;
        }
        if let Some(note) = &section.note {
            rows.extend(fold(note, list_w.saturating_sub(4) as usize).into_iter().map(Row::Note));
        }
    }
    let (list, detail_area) = match (history.zoom, wide) {
        (true, _) => (Rect::default(), inner),
        (false, true) => {
            for y in inner.y..inner.bottom() {
                put(buf, inner.x + list_w, y, inner.right(), "│", base.fg(DIM));
            }
            (Rect::new(inner.x, inner.y, list_w, inner.height), Rect::new(inner.x + list_w + 1, inner.y, inner.width - list_w - 1, inner.height))
        }
        (false, false) => {
            let list_h = (rows.len() as u16).clamp(1, (inner.height / 3).max(2));
            let rule = "─".repeat(inner.width as usize);
            put(buf, inner.x, inner.y + list_h, inner.right(), &rule, base.fg(DIM));
            (
                Rect::new(inner.x, inner.y, inner.width, list_h),
                Rect::new(inner.x, inner.y + list_h + 1, inner.width, inner.height.saturating_sub(list_h + 1)),
            )
        }
    };
    if !list.is_empty() {
        let at = rows.iter().position(|row| matches!(row, Row::Commit(index, _) if *index == history.sel)).unwrap_or(0);
        let top = (at + 1).saturating_sub(list.height as usize);
        let right = list.right();
        for (row, y) in rows.iter().skip(top).zip(list.y..list.bottom()) {
            match row {
                Row::Blank => {}
                Row::Title(section) => {
                    let count = match section.commits.len() {
                        0 => String::new(),
                        1 => " · 1 commit".to_string(),
                        n => format!(" · {n} commits"),
                    };
                    let x = put(buf, list.x + 1, y, right, &section.title, base.fg(ACCENT).add_modifier(Modifier::BOLD));
                    put(buf, x, y, right, &count, base.fg(DIM));
                }
                Row::Note(note) => {
                    put(buf, list.x + 2, y, right, note, base.fg(DIM));
                }
                Row::Commit(index, commit) => {
                    let chosen = *index == history.sel;
                    let style = if chosen { base.bg(SEL_BG) } else { base };
                    if chosen {
                        buf.set_style(Rect::new(list.x, y, list.width, 1), style);
                        put(buf, list.x, y, right, "▌", style.fg(ACCENT));
                    }
                    let age = relative(now, commit.time, false);
                    let x = put(buf, list.x + 1, y, right, &commit.short, style.fg(DIM));
                    let end = right.saturating_sub(width(&age) + 2);
                    put(buf, x + 1, y, end, commit.subject(), style);
                    put_right(buf, end, y, right.saturating_sub(1), &age, style.fg(DIM));
                    history.rows_at.push((Rect::new(list.x, y, list.width, 1), *index));
                }
            }
        }
    }

    // Le détail du commit choisi.
    history.page = detail_area.height as usize;
    let Some(commit) = sections.iter().flat_map(|section| &section.commits).nth(history.sel) else {
        return;
    };
    let lines = detail(commit, detail_area.width.saturating_sub(2) as usize, now);
    let most = lines.len().saturating_sub(detail_area.height as usize);
    history.scroll = history.scroll.min(most);
    let right = detail_area.right();
    for ((tone, text), y) in lines.iter().skip(history.scroll).zip(detail_area.y..detail_area.bottom()) {
        let style = match tone {
            Tone::Title => base.fg(Color::White).add_modifier(Modifier::BOLD),
            Tone::Plain => base,
            Tone::Dim => base.fg(DIM),
            Tone::Hunk => base.fg(ACCENT),
            Tone::Add => base.bg(TONES.add),
            Tone::Del => base.bg(TONES.del),
        };
        if matches!(tone, Tone::Add | Tone::Del) {
            buf.set_style(Rect::new(detail_area.x, y, detail_area.width, 1), style);
        }
        put(buf, detail_area.x + 1, y, right, text, style);
    }
    // Ce qu'il reste à lire sous l'écran.
    if history.scroll < most {
        let left = format!(" {} more ", most - history.scroll);
        put_right(buf, detail_area.x, detail_area.bottom() - 1, right, &left, base.fg(DIM));
    }
    if history.copying {
        draw_rows(buf, inner, " Copy ", " Esc to cancel ", &History::copy_rows(), None);
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::time::{Duration, Instant};

    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .current_dir(dir)
            .args(["-c", "user.name=Alice", "-c", "user.email=alice@example.com", "-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    fn commit(dir: &Path, path: &str, text: &str, message: &str) {
        std::fs::write(dir.join(path), text).unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", message]);
    }

    /// Un fichier de dix lignes : deux commits en changent la ligne 2, un autre
    /// la ligne 9, puis il change de nom.
    fn repo(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gitt-history-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        let text = |second: &str, ninth: &str| format!("one\n{second}\nthree\nfour\nfive\nsix\nseven\neight\n{ninth}\nten\n");
        commit(&dir, "old.txt", &text("two", "nine"), "feat: ten lines");
        commit(&dir, "old.txt", &text("TWO", "nine"), "fix: the second line shouts\n\nIt was too quiet to be heard from the back of the room, and the\nreaders at the back are the ones who asked.\n\n- louder\n- no longer\n\nRefs: #12");
        commit(&dir, "old.txt", &text("TWO", "NINE"), "fix: the ninth line too");
        git(&dir, &["mv", "old.txt", "new.txt"]);
        git(&dir, &["commit", "-q", "-m", "refactor: a better name"]);
        commit(&dir, "new.txt", &text("TWO!", "NINE"), "feat: with feeling");
        dir
    }

    fn wait(history: &mut History) {
        let limit = Instant::now() + Duration::from_secs(20);
        while history.loading() {
            history.poll();
            assert!(Instant::now() < limit, "git ne répond pas");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn side(lines: Option<(usize, usize)>) -> Vec<Side> {
        vec![Side { title: "History".to_string(), tip: "HEAD".to_string(), since: None, lines }]
    }

    fn subjects(history: &History) -> Vec<String> {
        history.commits().map(|commit| commit.subject().to_string()).collect()
    }

    fn press(history: &mut History, clipboard: &mut Clipboard, keys: &str) -> Outcome {
        let mut last = Outcome::Stay;
        for c in keys.chars() {
            let code = match c {
                '\n' => KeyCode::Enter,
                '\t' => KeyCode::Tab,
                '\u{1b}' => KeyCode::Esc,
                c => KeyCode::Char(c),
            };
            last = history.key(KeyEvent::new(code, KeyModifiers::NONE), clipboard);
        }
        last
    }

    fn screen(history: &mut History, width: u16, height: u16) -> String {
        let area = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(area);
        draw(&mut buf, area, history, 2_000_000_000);
        let mut out = String::new();
        for y in 0..height {
            for x in 0..width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    /// La sortie de git : un en-tête par commit, et de son diff les seuls blocs.
    #[test]
    fn the_log_is_cut_into_commits() {
        let text = format!(
            "{RECORD}aaa{FIELD}aa{FIELD}Alice{FIELD}a@x{FIELD}1700000000{FIELD}2023-11-14 22:13:20 +0000{FIELD}fix: one\n\nbody\n{END}\n\
             diff --git a/x.rs b/x.rs\nindex 1..2 100644\n--- a/x.rs\n+++ b/x.rs\n@@ -1,2 +1,2 @@\n one\n--- two\n+++ TWO\n\n\
             {RECORD}bbb{FIELD}bb{FIELD}Bob{FIELD}b@x{FIELD}0{FIELD}{FIELD}refactor: a name\n{END}\n\
             diff --git a/old.rs b/x.rs\nsimilarity index 100%\nrename from old.rs\nrename to x.rs\n"
        );
        let commits = parse(&text);
        assert_eq!(commits.len(), 2);
        let first = &commits[0];
        assert_eq!((first.hex.as_str(), first.short.as_str(), first.author.as_str(), first.mail.as_str(), first.time), ("aaa", "aa", "Alice", "a@x", 1_700_000_000));
        assert_eq!((first.subject(), first.message.as_str()), ("fix: one", "fix: one\n\nbody"));
        // Une ligne retirée qui commence par deux tirets n'est pas un en-tête.
        assert_eq!(first.patch, ["@@ -1,2 +1,2 @@", " one", "--- two", "+++ TWO"]);
        assert_eq!(commits[1].patch, ["rename from old.rs", "rename to x.rs"]);
        assert!(parse("").is_empty());
    }

    /// Un message coupé à 72 colonnes se recolle par paragraphe ; ce qui est
    /// une liste ou un pied de message reste ligne à ligne.
    #[test]
    fn a_message_is_read_by_paragraph() {
        let body = "It was too quiet to be heard from the back of the room, and the\nreaders at the back are the ones who asked.\n\n- louder, and this item is long enough to reach the edge of it\n- no longer\n\nCo-Authored-By: Someone With A Long Name <someone@example.com>\nRefs: #12";
        assert_eq!(
            paragraphs(body),
            [
                "It was too quiet to be heard from the back of the room, and the readers at the back are the ones who asked.",
                "",
                "- louder, and this item is long enough to reach the edge of it",
                "- no longer",
                "",
                "Co-Authored-By: Someone With A Long Name <someone@example.com>",
                "Refs: #12",
            ]
        );
        assert_eq!(chop("abcdefgh", 3), ["abc", "def", "gh"]);
    }

    /// L'historique d'un fichier suit ses renommages ; celui d'un bloc ne garde
    /// que les commits qui ont touché ses lignes, et de chacun ce qu'il leur a fait.
    #[test]
    fn a_file_and_a_block_have_their_history() {
        let dir = repo("scopes");
        let mut clipboard = Clipboard::default();

        // Sans bloc : le fichier, et rien entre quoi passer.
        let mut file = History::open(&dir, "new.txt", side(None), false);
        assert!(file.loading() && file.sections().is_none());
        assert!(screen(&mut file, 100, 12).contains("Reading the history of the file"));
        wait(&mut file);
        assert_eq!((file.scope, file.has_block()), (Scope::File, false));
        assert_eq!(subjects(&file), ["feat: with feeling", "refactor: a better name", "fix: the ninth line too", "fix: the second line shouts", "feat: ten lines"]);
        assert_eq!(file.sections().unwrap()[0].note, None);
        assert_eq!(press(&mut file, &mut clipboard, "\t"), Outcome::Stay);
        assert_eq!(file.scope, Scope::File);

        // La ligne 2 : trois commits, et le renommage n'en est pas.
        let mut block = History::open(&dir, "new.txt", side(Some((2, 2))), false);
        wait(&mut block);
        assert_eq!(block.scope, Scope::Block);
        assert_eq!(subjects(&block), ["feat: with feeling", "fix: the second line shouts", "feat: ten lines"]);
        assert_eq!(block.current().unwrap().patch, ["@@ -2,1 +2,1 @@", "-TWO", "+TWO!"]);

        // `Tab` élargit au fichier, et le commit choisi le reste.
        press(&mut block, &mut clipboard, "j");
        assert_eq!(block.current().unwrap().subject(), "fix: the second line shouts");
        press(&mut block, &mut clipboard, "\t");
        wait(&mut block);
        assert_eq!((block.scope, subjects(&block).len()), (Scope::File, 5));
        assert_eq!(block.current().unwrap().subject(), "fix: the second line shouts");
        // Le retour ne relit pas git : la liste est gardée.
        press(&mut block, &mut clipboard, "\t");
        assert!(!block.loading() && block.scope == Scope::Block);
        assert_eq!(block.current().unwrap().subject(), "fix: the second line shouts");

        // Un fichier que git ne connaît pas encore, et une révision qui n'existe pas.
        let mut new = History::open(&dir, "nowhere.txt", side(None), false);
        wait(&mut new);
        assert_eq!(new.sections().unwrap()[0].note.as_deref(), Some("No commit touches this file yet"));
        assert!(new.current().is_none());
        assert_eq!(press(&mut new, &mut clipboard, "y\n"), Outcome::Stay);
        let mut lost = History::open(&dir, "new.txt", vec![Side { title: "History".to_string(), tip: "no-such-ref".to_string(), since: None, lines: None }], false);
        wait(&mut lost);
        assert!(lost.sections().unwrap()[0].note.as_deref().is_some_and(|note| note.contains("no-such-ref")), "{:?}", lost.sections());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Le panneau : la liste, le détail du commit choisi, et ses touches.
    #[test]
    fn the_panel_is_read_with_the_keyboard() {
        let dir = repo("panel");
        let mut clipboard = Clipboard::default();
        let mut history = History::open(&dir, "new.txt", side(Some((2, 2))), false);
        wait(&mut history);
        press(&mut history, &mut clipboard, "j");
        let shown = screen(&mut history, 120, 20);
        for part in [
            "─ History · new.txt · this block ─",
            "fix: the second line shouts",
            "▌",
            // Le paragraphe recollé, puis replié à la largeur du détail.
            "It was too quiet to be heard from the back of the room, and the",
            "- louder",
            "Refs: #12",
            "@@ -2,1 +2,1 @@",
            "-two",
            "+TWO",
            "Tab file / block · Enter widens · y copies · Esc closes",
        ] {
            assert!(shown.contains(part), "« {part} » manque :\n{shown}");
        }
        // Étroit, la liste passe au-dessus du détail.
        let narrow = screen(&mut history, 70, 26);
        assert!(narrow.contains("fix: the second line shouts") && narrow.contains("+TWO") && narrow.contains("─────"), "{narrow}");

        // `y` ouvre le menu de copie, avec les lettres de gitlog.
        press(&mut history, &mut clipboard, "y");
        assert!(screen(&mut history, 120, 20).contains("this line: the hash"));
        let hex = history.current().unwrap().hex.clone();
        assert!(matches!(press(&mut history, &mut clipboard, "y"), Outcome::Said(_)));
        assert_eq!(clipboard.taken(), Some(hex.clone()));
        press(&mut history, &mut clipboard, "ys");
        assert_eq!(clipboard.taken().as_deref(), Some("fix: the second line shouts"));
        press(&mut history, &mut clipboard, "ya");
        assert_eq!(clipboard.taken().as_deref(), Some("Alice <alice@example.com>"));
        press(&mut history, &mut clipboard, "ym");
        assert!(clipboard.taken().is_some_and(|message| message.starts_with("fix: the second line shouts\n\nIt was") && message.ends_with("Refs: #12")));
        // Une autre touche referme le menu sans copier, ni agir pour son compte.
        assert_eq!(press(&mut history, &mut clipboard, "yj"), Outcome::Stay);
        assert_eq!(history.current().unwrap().hex, hex);

        // `Entrée` agrandit le détail ; Échap en revient avant de fermer.
        press(&mut history, &mut clipboard, "\n");
        assert!(history.zoom);
        let wide = screen(&mut history, 120, 20);
        assert!(wide.contains("Enter narrows") && !wide.contains("feat: with feeling"), "{wide}");
        assert_eq!(press(&mut history, &mut clipboard, "\u{1b}"), Outcome::Stay);
        assert!(!history.zoom);
        // Les bornes de la liste, et un clic qui choisit.
        press(&mut history, &mut clipboard, "Gjjj");
        assert_eq!(history.current().unwrap().subject(), "feat: ten lines");
        press(&mut history, &mut clipboard, "gk");
        assert_eq!(history.sel, 0);
        screen(&mut history, 120, 20);
        let (rect, index) = history.rows_at[1];
        history.click(rect.x + 3, rect.y);
        assert_eq!((history.sel, index), (1, 1));
        // Le détail ne défile pas au-delà de ce qu'il y a à lire.
        history.scroll_by(500);
        screen(&mut history, 120, 12);
        assert!(history.scroll > 0 && history.scroll < 30, "{}", history.scroll);
        assert_eq!(press(&mut history, &mut clipboard, "L"), Outcome::Close);
        assert_eq!(press(&mut history, &mut clipboard, "q"), Outcome::Close);

        // Dans un outil qui sait y aller, `Entrée` rend le commit.
        let mut jumping = History::open(&dir, "new.txt", side(None), true);
        wait(&mut jumping);
        let hex = jumping.current().unwrap().hex.clone();
        assert!(screen(&mut jumping, 120, 20).contains("Enter goes there"));
        assert_eq!(press(&mut jumping, &mut clipboard, "\n"), Outcome::Open(hex));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Dans une fusion, chaque côté ne remonte que jusqu'à l'ancêtre commun.
    #[test]
    fn each_side_goes_back_to_the_common_ancestor() {
        let dir = repo("sides");
        let text = |second: &str, ninth: &str| format!("one\n{second}\nthree\nfour\nfive\nsix\nseven\neight\n{ninth}\nten\n");
        git(&dir, &["checkout", "-q", "-b", "feature"]);
        commit(&dir, "new.txt", &text("two, theirs", "NINE"), "feat: theirs on line two");
        commit(&dir, "new.txt", &text("two, theirs", "nine, theirs"), "feat: theirs on line nine");
        git(&dir, &["checkout", "-q", "main"]);
        commit(&dir, "new.txt", &text("two, ours", "NINE"), "feat: ours on line two");
        let sides = vec![
            Side { title: "Ours · main".to_string(), tip: "main".to_string(), since: Some("feature".to_string()), lines: Some((2, 2)) },
            // Ce côté n'a aucune ligne du bloc : il retombe sur le fichier.
            Side { title: "Theirs · feature".to_string(), tip: "feature".to_string(), since: Some("main".to_string()), lines: None },
        ];
        let mut history = History::open(&dir, "new.txt", sides, false);
        wait(&mut history);
        let sections = history.sections().unwrap();
        let of = |section: &Section| section.commits.iter().map(|commit| commit.subject().to_string()).collect::<Vec<_>>();
        assert_eq!(of(&sections[0]), ["feat: ours on line two"]);
        assert_eq!(of(&sections[1]), ["feat: theirs on line nine", "feat: theirs on line two"]);
        assert_eq!(sections[1].note.as_deref(), Some("No line of the block on this side: the history of the file"));
        let shown = screen(&mut history, 120, 16);
        for part in ["Ours · main · 1 commit ", "Theirs · feature · 2 commits", "No line of the block on this side"] {
            assert!(shown.contains(part), "« {part} » manque :\n{shown}");
        }
        // `j` passe d'un côté à l'autre : la liste est une.
        let mut clipboard = Clipboard::default();
        press(&mut history, &mut clipboard, "jj");
        assert_eq!(history.current().unwrap().subject(), "feat: theirs on line two");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
