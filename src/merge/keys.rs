//! Clavier et souris de `gitmerge` : chaque touche, chaque geste devient une
//! action de l'application. En mode insertion, les touches s'écrivent.

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Position;

use crate::kit::Tool;
use crate::kit::config::config;
use crate::kit::edit::{Edit, Entry, Mode, Read, held};
use crate::kit::term::Screen;
use crate::merge::app::{Action, App, Asking};
use crate::merge::model::Side;
use crate::merge::ui;

/// Rangées défilées par cran de molette.
const WHEEL: isize = 3;

impl Screen for App {
    fn tick(&mut self) -> bool {
        App::tick(self)
    }

    fn busy(&self) -> bool {
        App::busy(self)
    }

    fn on_key(&mut self, key: KeyEvent) -> bool {
        on_key(self, key).map(|action| self.apply(action)).is_some()
    }

    fn on_mouse(&mut self, mouse: MouseEvent) -> bool {
        on_mouse(self, mouse).map(|action| self.apply(action)).is_some()
    }

    fn draw(&mut self, frame: &mut Frame) {
        ui::draw(frame, self);
    }

    fn caret_bar(&self) -> bool {
        self.mode == Mode::Insert && self.prompt.is_none() && !self.help && self.confirm.is_none()
    }

    fn should_quit(&self) -> bool {
        self.should_quit
    }
}

/// Actions de `gitmerge` et leur touche d'origine, celles de l'édition du
/// résultat comprises. En mode insertion les touches s'écrivent : rien n'y est
/// déplacé.
pub const BINDINGS: &[(&str, &str)] = &[
    ("quit", "q"),
    ("up", "k"),
    ("down", "j"),
    ("top", "g"),
    ("bottom", "G"),
    ("next-conflict", "n"),
    ("previous-conflict", "N"),
    ("next-change", "}"),
    ("previous-change", "{"),
    ("take-ours", ">"),
    ("take-theirs", "<"),
    ("keep", "space"),
    ("merge", "m"),
    ("merge-all", "M"),
    ("stage", "S"),
    ("refresh", "R"),
    ("wrap", "z"),
    ("copy-line", "y"),
    ("find", "/"),
    ("help", "?"),
    ("left", "h"),
    ("right", "l"),
    ("line-start", "0"),
    ("line-end", "$"),
    ("first-word", "^"),
    ("word-next", "w"),
    ("word-previous", "b"),
    ("word-end", "e"),
    ("insert", "i"),
    ("append", "a"),
    ("insert-line-start", "I"),
    ("append-line-end", "A"),
    ("open-below", "o"),
    ("open-above", "O"),
    ("delete-char", "x"),
    ("delete-line", "d"),
    ("undo", "u"),
    ("paste", "p"),
    ("paste-before", "P"),
    ("select", "v"),
    ("select-lines", "V"),
    ("propose", "alt+m"),
    ("propose-all", "alt+M"),
    ("propose-with-a-note", "alt+n"),
    ("propose-all-with-a-note", "alt+N"),
    ("reasoning", "alt+r"),
    ("history", "L"),
    ("open-file", "f"),
];

pub fn on_key(app: &mut App, key: KeyEvent) -> Option<Action> {
    let (ctrl, alt) = held(key);
    if ctrl && key.code == KeyCode::Char('c') {
        return Some(Action::Quit);
    }
    // Une question est posée : `y` l'accepte, toute autre touche l'annule.
    if app.confirm.is_some() {
        return Some(Action::Answer(matches!(key.code, KeyCode::Char('y' | 'Y'))));
    }
    if app.help {
        return matches!(key.code, KeyCode::Esc | KeyCode::Char('?' | 'q')).then_some(Action::Help);
    }
    if app.prompt.is_some() {
        // Dans une liste où l'on choisit, les flèches et `Tab` la parcourent.
        let choosing = app.asking == Asking::Open;
        return Some(match key.code {
            KeyCode::Char('v') if ctrl => Action::PromptPaste,
            KeyCode::Char(c) if !ctrl && !alt => Action::PromptKey(c),
            KeyCode::Up | KeyCode::BackTab if choosing => Action::PromptMove(-1),
            KeyCode::Down | KeyCode::Tab if choosing => Action::PromptMove(1),
            KeyCode::Backspace => Action::PromptBackspace,
            KeyCode::Enter => Action::PromptSubmit,
            KeyCode::Esc => Action::PromptCancel,
            _ => return None,
        });
    }
    // L'historique est ouvert : toutes les touches sont à lui.
    if app.history.is_some() {
        return Some(Action::HistoryKey(key));
    }
    // Le journal du modèle est ouvert : il retient les touches, comme l'aide.
    if app.trace.is_some() {
        return match key.code {
            KeyCode::Esc | KeyCode::Char('q') => Some(Action::Trace),
            KeyCode::Char('r' | 'R') if alt => Some(Action::Trace),
            KeyCode::Char('j') | KeyCode::Down => Some(Action::TraceScroll(-1)),
            KeyCode::Char('k') | KeyCode::Up => Some(Action::TraceScroll(1)),
            KeyCode::PageDown | KeyCode::Char(' ') => Some(Action::TraceScroll(-12)),
            KeyCode::PageUp => Some(Action::TraceScroll(12)),
            KeyCode::Char('g') => Some(Action::TraceScroll(isize::MAX)),
            KeyCode::Char('G') => Some(Action::TraceScroll(isize::MIN)),
            _ => None,
        };
    }
    // Une proposition est à l'examen : ces touches lui répondent, les autres
    // continuent de servir — on doit pouvoir lire le code avant de décider. En
    // insertion, rien n'est détourné : les touches s'écrivent.
    if app.mode == Mode::Normal
        && let Some(review) = &app.review
    {
        // Le panneau des raisons retient les touches, comme l'aide.
        if review.explain {
            return match key.code {
                KeyCode::Enter if alt => Some(Action::AcceptAll),
                KeyCode::Enter => Some(Action::Accept),
                KeyCode::Tab => Some(Action::Idea(1)),
                KeyCode::BackTab => Some(Action::Idea(-1)),
                KeyCode::Esc | KeyCode::Char('e' | 'q') => Some(Action::Explain),
                _ => None,
            };
        }
        // Plusieurs propositions : `n` et `N` passent de l'une à l'autre, et
        // `Alt+Entrée` les garde toutes d'un coup. Les flèches aussi : ce qu'une
        // proposition demande dans un autre fichier est « à droite » de son
        // bloc, et l'écran le montre. `h` et `l` restent au curseur.
        let several = review.several();
        let answered = match key.code {
            KeyCode::Enter if alt => Some(Action::AcceptAll),
            KeyCode::Enter => Some(Action::Accept),
            KeyCode::Esc => Some(Action::Refuse),
            KeyCode::Char('e') if !alt => Some(Action::Explain),
            KeyCode::Tab => Some(Action::Idea(1)),
            KeyCode::BackTab => Some(Action::Idea(-1)),
            KeyCode::Char('n') if several && !alt => Some(Action::Judge(1)),
            KeyCode::Char('N') if several && !alt => Some(Action::Judge(-1)),
            KeyCode::Right if several && !alt && !ctrl => Some(Action::Judge(1)),
            KeyCode::Left if several && !alt && !ctrl => Some(Action::Judge(-1)),
            _ => None,
        };
        if answered.is_some() {
            return answered;
        }
    }
    // Une sélection est en cours : ces touches agissent dessus, les mouvements
    // l'étendent d'eux-mêmes puisqu'ils déplacent le curseur.
    if app.pick.is_some() && app.mode == Mode::Normal {
        let answered = match key.code {
            KeyCode::Char('y') => Some(Action::Yank),
            KeyCode::Char('d' | 'x') => Some(Action::Cut),
            KeyCode::Esc => Some(Action::Unpick),
            _ => None,
        };
        if answered.is_some() {
            return answered;
        }
    }
    // Le modèle travaille : on peut y renoncer.
    if app.pending.is_some() && app.mode == Mode::Normal && key.code == KeyCode::Esc {
        return Some(Action::Refuse);
    }
    if ctrl && key.code == KeyCode::Char('s') {
        return Some(Action::Save);
    }
    // Coller sous la touche que tout le monde connaît, dans les deux modes.
    if ctrl && key.code == KeyCode::Char('v') {
        return Some(Action::Edit(Edit::Paste { before: app.mode == Mode::Insert }));
    }
    // En mode normal, les touches sont des commandes : celles qu'on a
    // redéfinies se lisent comme celles d'origine. En insertion, elles
    // s'écrivent, et rien ne les déplace.
    let key = match app.mode {
        Mode::Normal => config().keys(Tool::Merge).read(key)?,
        Mode::Insert => key,
    };
    match app.keys.read(app.mode, key) {
        Read::Edit(edit) => return Some(Action::Edit(edit)),
        Read::Wait => return Some(Action::Redraw),
        Read::Pass => {}
    }
    // La demande au modèle tient sous Alt, dans les deux modes : elle prolonge
    // le `m` de la fusion mot à mot sans prendre une touche à l'éditeur.
    if let KeyCode::Char(letter) = key.code
        && key.modifiers.contains(KeyModifiers::ALT)
    {
        // La majuscule vaut pour tout le fichier, comme `M` après `m` ; `n`
        // ajoute une consigne avant de demander.
        let all = letter.is_uppercase();
        match letter.to_ascii_lowercase() {
            'm' => return Some(Action::Propose { note: false, all }),
            'n' => return Some(Action::Propose { note: true, all }),
            'r' => return Some(Action::Trace),
            _ => {}
        }
    }
    // D'une ligne à l'autre, dans les deux modes.
    let moved = match key.code {
        KeyCode::Up => Some(Action::Move(-1)),
        KeyCode::Down => Some(Action::Move(1)),
        KeyCode::PageUp => Some(Action::Page(-1)),
        KeyCode::PageDown => Some(Action::Page(1)),
        _ => None,
    };
    if moved.is_some() || app.mode == Mode::Insert || ctrl || alt {
        return moved;
    }
    Some(match key.code {
        KeyCode::Char('q') => Action::Quit,
        KeyCode::Esc => Action::Back,
        KeyCode::Char('?') => Action::Help,
        KeyCode::Char('j') => Action::Move(1),
        KeyCode::Char('k') => Action::Move(-1),
        KeyCode::Char('g') => Action::Top,
        KeyCode::Char('G') => Action::Bottom,
        KeyCode::Enter => Action::Edit(Edit::Insert(Entry::Here)),
        // Comme dans toute la suite : `n` suit ce qu'il y a à voir dans le code,
        // `Tab` passe au voisin du niveau au-dessus.
        KeyCode::Char('n') => Action::Next(1),
        KeyCode::Char('N') => Action::Next(-1),
        KeyCode::Tab => Action::File(1),
        KeyCode::BackTab => Action::File(-1),
        KeyCode::Char('}') => Action::Change(1),
        KeyCode::Char('{') => Action::Change(-1),
        KeyCode::Char('>') => Action::Take(Side::Left),
        KeyCode::Char('<') => Action::Take(Side::Right),
        KeyCode::Char(' ') => Action::Dismiss,
        KeyCode::Char('m') => Action::Merge { all: false },
        KeyCode::Char('M') => Action::Merge { all: true },
        KeyCode::Char('S') => Action::Stage,
        KeyCode::Char('R') => Action::Reload,
        KeyCode::Char('z') => Action::Wrap,
        KeyCode::Char('L') => Action::History,
        KeyCode::Char('f') => Action::Open,
        KeyCode::Char('/') => Action::Find,
        KeyCode::Char('v') => Action::Pick { lines: false },
        KeyCode::Char('V') => Action::Pick { lines: true },
        _ => return None,
    })
}

pub fn on_mouse(app: &App, mouse: MouseEvent) -> Option<Action> {
    if app.help || app.confirm.is_some() || app.prompt.is_some() {
        return None;
    }
    // L'historique ouvert : la molette fait défiler son détail, un clic y
    // choisit un commit.
    if app.history.is_some() {
        return match mouse.kind {
            MouseEventKind::ScrollUp => Some(Action::HistoryScroll(-WHEEL)),
            MouseEventKind::ScrollDown => Some(Action::HistoryScroll(WHEEL)),
            MouseEventKind::Down(MouseButton::Left) => Some(Action::HistoryClick(mouse.column, mouse.row)),
            _ => None,
        };
    }
    match mouse.kind {
        MouseEventKind::ScrollUp => Some(Action::Scroll(-WHEEL)),
        MouseEventKind::ScrollDown => Some(Action::Scroll(WHEEL)),
        MouseEventKind::Down(MouseButton::Left) => Some(Action::Click(Position::new(mouse.column, mouse.row))),
        _ => None,
    }
}
