//! Rendu de `gitmerge` : trois colonnes alignées rangée par rangée. La nôtre à
//! gauche, celle qui arrive à droite, le résultat au milieu avec le curseur.
//! Seules les rangées visibles sont lues, colorées et dessinées.

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

use crate::kit::edit::{self, Mode};
use crate::kit::history;
use crate::kit::paint::{
    ACCENT, DIM, FIND_BG, FIND_CURRENT_BG, MIN_WRAP, PANEL_BG, SEL_BG, SELECT_BG, SYNTAX_TONES, TONES, VOID_BG, draw_find_bar,
    MenuRow, draw_flash, draw_help, draw_panel, draw_repo_title, draw_rows, find_status, mark_span, now_secs, put, put_right, put_tinted, tail, width,
};
use crate::kit::syntax::Tint;
use crate::ai::{Entry, Journal};
use crate::merge::app::{App, Asking, Confirm, FileState, Follow, HitMap, MAX_BLOCKS, Pick, Review, SCROLL_MARGIN, Sheet, Trace, Verdict};
use crate::merge::model::{Kind, Row, Segment, Side, State, Touched, word_marks};

/// Fond d'un côté écarté, et du résultat d'un bloc où rien n'a été pris.
const IGNORED_BG: Color = Color::Indexed(238);
const IGNORED_LINE: Color = Color::Indexed(241);
const IGNORED_WORD: Color = Color::Indexed(244);
/// Fond d'un conflit qui se fusionne mot à mot : ni rouge, puisqu'il n'y a rien à
/// décider, ni vert, puisque rien n'est encore fait.
const SIMPLE_BG: Color = Color::Indexed(58);
const SIMPLE_SYNTAX_BG: Color = Color::Rgb(66, 50, 0);
const SIMPLE_LINE: Color = Color::Indexed(100);
const SIMPLE_LINE_SYNTAX: Color = Color::Rgb(104, 80, 0);
const SIMPLE_WORD: Color = Color::Indexed(142);
const SIMPLE_WORD_SYNTAX: Color = Color::Rgb(142, 110, 0);
/// Deuxième teinte d'un côté pris : la ligne qu'il change. Le vert en a la
/// place, contrairement au rouge — un conflit garde partout le plus sombre des
/// rouges, où le code se lit, et n'a plus que le marqueur des mots pour dire où
/// est la différence.
const LINE_ADD: Color = Color::Indexed(28);
const LINE_ADD_SYNTAX: Color = Color::Rgb(0, 88, 0);
/// Fond d'un passage du résultat retouché à la main. Sous la coloration
/// syntaxique il est plus sombre, comme les autres fonds, mais reste bleu une
/// fois ramené à 256 couleurs.
const MANUAL_BG: Color = Color::Indexed(23);
const MANUAL_SYNTAX_BG: Color = Color::Rgb(0, 55, 75);
/// Sablier du bloc que le modèle tient, dans la gouttière. En mode sobre, ce
/// que tout terminal sait afficher.
const SPIN: [&str; 4] = ["⠋", "⠙", "⠹", "⠸"];
const SPIN_PLAIN: [&str; 4] = ["|", "/", "-", "\\"];
/// Fonds d'une proposition du modèle, à l'examen : ni prise ni écartée, un
/// violet qu'on ne confond avec rien d'autre dans la palette. Comme les autres,
/// il tient en trois tons, et reste violet une fois ramené à 256 couleurs.
const PROPOSED_BG: Color = Color::Indexed(54);
const PROPOSED_LINE: Color = Color::Indexed(91);
const PROPOSED_WORD: Color = Color::Indexed(134);
const PROPOSED_SYNTAX_BG: Color = Color::Rgb(52, 10, 96);
const PROPOSED_LINE_SYNTAX: Color = Color::Rgb(88, 24, 140);
const PROPOSED_WORD_SYNTAX: Color = Color::Rgb(132, 60, 180);
/// Teinte du texte qui parle de la proposition : la ligne d'état, le panneau.
const PROPOSED_FG: Color = Color::Indexed(177);
/// Place laissée au titre du résultat, rôle et chemin, avant d'y dire aussi où
/// mènent les flèches pendant un examen.
const WAYS_ROOM: u16 = 30;
/// Flèches qui prennent un côté.
const TAKE_LEFT: &str = "»";
const TAKE_RIGHT: &str = "«";

/// Colonnes de l'écran : de chaque côté une version, sa flèche et un filet ; au
/// milieu, le résultat.
#[derive(Clone, Copy)]
struct Columns {
    left: (u16, u16),
    left_gutter: u16,
    left_bar: u16,
    mid: (u16, u16),
    right_bar: u16,
    right_gutter: u16,
    right: (u16, u16),
    /// Deux colonnes seulement : un fichier ouvert à côté des conflits n'a
    /// rien à droite, et son résultat prend la place.
    two: bool,
}

impl Columns {
    fn new(area: Rect) -> Columns {
        // Trois tiers, une fois ôtés les deux filets et les deux flèches.
        let side = (area.width - 4) / 3;
        let left = (area.x, area.x + side);
        let mid = (left.1 + 2, area.right() - side - 2);
        Columns { left, left_gutter: left.1, left_bar: left.1 + 1, mid, right_bar: mid.1, right_gutter: mid.1 + 1, right: (mid.1 + 2, area.right()), two: false }
    }

    /// La colonne de gauche reste où elle est d'un fichier à l'autre ; celle du
    /// milieu va jusqu'au bord, et il n'y a ni filet ni flèche à droite.
    fn beside(area: Rect) -> Columns {
        let three = Columns::new(area);
        let end = area.right();
        Columns { mid: (three.mid.0, end), right_bar: end, right_gutter: end, right: (end, end), two: true, ..three }
    }
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    let buf = frame.buffer_mut();
    app.hit = HitMap::default();
    if area.width < 40 || area.height < 8 {
        put(buf, area.x, area.y, area.right(), "Window too small", Style::new());
        return;
    }
    let cols = if app.beside() { Columns::beside(area) } else { Columns::new(area) };
    let body = Rect::new(area.x, area.y + 2, area.width, area.height - 3);
    draw_header(buf, app, Rect::new(area.x, area.y, area.width, 1));
    draw_rule(buf, app, cols, Rect::new(area.x, area.y + 1, area.width, 1));

    // Une proposition ne se teinte que dans le fichier où elle est : celui du
    // conflit, ou celui où elle demande une modification.
    let proposed = match &app.review {
        Some(review) => Segs::of(review.open_in(app.current)),
        None => Segs::default(),
    };
    let cursor = app.sheet().map(|sheet| (sheet.row, sheet.col));
    let pick = app.pick.zip(cursor).map(|(pick, (row, col))| (pick, row, col));
    // Le bloc en cours de résolution, s'il est dans ce fichier.
    let working = app
        .pending
        .as_ref()
        .filter(|pending| pending.file == app.current)
        .map(|pending| (Segs::of(pending.segs.iter().copied()), pending.ask.frame()));
    let view = View { wrap: app.wrap, mode: app.mode, syntax: app.syntax, proposed, pick, working, plain: app.plain };
    // Le fichier ouvert, ou ce qui tient lieu de document : un refus, ou la fin.
    let (message, caret) = match app.files.get_mut(app.current).map(|file| &mut file.state) {
        Some(FileState::Open(sheet)) => {
            let drawn = draw_sheet(buf, sheet, body, cols, view);
            app.page = body.height as usize;
            // Sans colonne de droite, aucun clic n'y prend rien.
            let right_gutter = if cols.two { u16::MAX } else { cols.right_gutter };
            let (left_gutter, code) = (cols.left_gutter, (drawn.code_x, cols.mid.1));
            let wrap = drawn.wrap;
            app.hit = HitMap { body, lines: drawn.lines, left_gutter, right_gutter, code, wrap, ..app.hit.clone() };
            (Vec::new(), drawn.caret)
        }
        Some(FileState::Refused(why)) if cols.two => (vec![format!("This file does not open here: {why}."), "Shift+Tab goes back to the conflicts.".to_string()], None),
        Some(FileState::Refused(why)) => (
            vec![
                format!("This conflict cannot be resolved here: {why}."),
                "Settle it with git (git add, git rm), then press R to read the conflicts again.".to_string(),
            ],
            None,
        ),
        Some(FileState::Unread) => (Vec::new(), None),
        None => (vec!["No conflicted file left.".to_string(), "q quits.".to_string()], None),
    };
    for (line, text) in message.iter().enumerate() {
        let style = if line == 0 { Style::new().add_modifier(Modifier::BOLD) } else { Style::new().fg(DIM) };
        put(buf, body.x + 2, body.y + 1 + line as u16, body.right() - 1, text, style);
    }
    draw_status(buf, app, Rect::new(area.x, area.bottom() - 1, area.width, 1));
    // Une question ou une saisie occupent la ligne d'état : aucun message ne les recouvre.
    if app.confirm.is_none() && app.prompt.is_none() {
        draw_flash(buf, area, app.flash());
    }
    // `y` attend sa suite : ce qu'il sait copier ici, comme dans `gitlog`.
    if app.keys.pending() == Some('y') && app.mode == Mode::Normal && !app.help {
        let rows: Vec<MenuRow> = app.copy_menu().into_iter().map(|(key, text, live)| MenuRow::new(key, text, live)).collect();
        draw_rows(buf, Rect::new(area.x, area.y + 2, area.width, area.height.saturating_sub(3)), " Copy ", " Esc to cancel ", &rows, None);
    }
    // `f` : les fichiers qui répondent à la saisie, au-dessus d'elle.
    if let Some(picker) = app.picker.as_ref().filter(|_| app.asking == Asking::Open && app.prompt.is_some()) {
        let room = Rect::new(area.x, area.y + 2, area.width, area.height.saturating_sub(3));
        // La liste défile pour garder en vue celui qu'on choisit.
        let fits = (room.height.saturating_sub(2) as usize).clamp(1, 14);
        let top = picker.at.saturating_sub(fits - 1);
        let rows: Vec<MenuRow> = picker.found.iter().skip(top).take(fits).map(|path| MenuRow::new("", tail(path, area.width.saturating_sub(12)), true)).collect();
        match rows.is_empty() {
            true => draw_rows(buf, room, " Open a file beside the conflicts ", " Esc to cancel ", &[MenuRow::new("", "no file matches", false)], None),
            false => draw_rows(buf, room, " Open a file beside the conflicts ", " ↑ ↓ choose · Enter opens ", &rows, Some(picker.at - top)),
        }
    }
    if app.help {
        draw_help(buf, area, SHORTCUTS);
    }
    if let Some(review) = app.review.as_ref().filter(|review| review.explain) {
        draw_why(buf, area, review);
    }
    // Le journal du modèle, par-dessus tout le reste. Sa lecture se borne ici à
    // ce qu'il contient : remonter au-delà du début ne mène nulle part.
    if let Some(trace) = app.trace {
        let back = match app.shown_journal() {
            Some((journal, live)) => draw_trace(buf, area, journal, live, trace.back, app.plain),
            None => 0,
        };
        app.trace = Some(Trace { back });
    }
    if let Some(history) = &mut app.history {
        history::draw(buf, area, history, now_secs());
    }
    // Le curseur du terminal se pose en dernier, et seulement quand rien ne
    // recouvre le document : sinon le terminal n'en montre aucun.
    let covered = app.trace.is_some() || app.history.is_some();
    let busy = app.help || app.confirm.is_some() || app.prompt.is_some() || covered || app.review.as_ref().is_some_and(|review| review.explain);
    if let Some(at) = caret.filter(|_| !busy) {
        frame.set_cursor_position(at);
    }
}

/// En-tête : le dépôt, l'opération en cours, et où l'on en est dans les fichiers.
fn draw_header(buf: &mut Buffer, app: &mut App, area: Rect) {
    let end = area.right() - 1;
    let dim = Style::new().fg(DIM);
    let staged = app.files.iter().filter(|file| file.staged()).count();
    let mut count = match app.files.len() {
        0 => String::new(),
        len => format!("file {}/{len}", app.current + 1),
    };
    if staged > 0 {
        count = format!("{count} · {staged} staged");
    }
    let count_x = put_right(buf, area.x + 10, area.y, end, &count, dim);
    let text_end = count_x.saturating_sub(2);
    let (x, folder, remote) = draw_repo_title(buf, &app.repo, app.plain, (area.x + 1, area.y, text_end));
    (app.hit.folder, app.hit.remote) = (Some(folder), remote);
    let what = match app.incoming.operation {
        "" => format!(" · conflicts on {}", app.ours),
        operation => format!(" · {operation}: {} → {}", app.incoming.name, app.ours),
    };
    put(buf, x, area.y, text_end, &what, dim);
}

/// Filet sous l'en-tête ; il porte le titre de chaque colonne.
fn draw_rule(buf: &mut Buffer, app: &App, cols: Columns, area: Rect) {
    let dim = Style::new().fg(DIM);
    let bold = Style::new().add_modifier(Modifier::BOLD);
    for x in area.left()..area.right() {
        put(buf, x, area.y, area.right(), "─", dim);
    }
    let Some(file) = app.file() else { return };
    let sheet = file.sheet();
    if sheet.is_some() {
        put(buf, cols.left_bar, area.y, area.right(), "┬", dim);
        if !cols.two {
            put(buf, cols.right_bar, area.y, area.right(), "┬", dim);
        }
    }
    // Un titre : son rôle en gras, puis ce que c'est.
    let title = |buf: &mut Buffer, (x, end): (u16, u16), role: &str, what: &str| {
        let end = end.saturating_sub(1);
        let x = put(buf, x + 1, area.y, end, &format!(" {role}"), bold);
        let room = end.saturating_sub(x + 4);
        put(buf, x, area.y, end, &format!(" · {} ", tail(what, room)), dim)
    };
    if sheet.is_none() {
        title(buf, (area.x, area.right()), "result", &file.entry.path);
        return;
    }
    title(buf, cols.left, "ours", &app.ours);
    if !cols.two {
        title(buf, cols.right, "theirs", &app.incoming.name);
    }
    // Au milieu, le fichier et son état : conflits qui restent, résultat non écrit, réglé.
    let state = sheet.map(|sheet| match (sheet.unresolved(), sheet.staged, sheet.dirty) {
        (_, true, _) => ("staged ".to_string(), Color::LightGreen),
        // À côté des conflits, un fichier qu'on n'a pas touché n'attend rien.
        (0, _, false) if file.beside && !sheet.saved => ("beside the conflicts ".to_string(), DIM),
        (0, _, true) => ("not saved ".to_string(), Color::Yellow),
        (0, _, false) if sheet.saved => ("saved ".to_string(), Color::LightGreen),
        (0, ..) => ("no conflict left ".to_string(), Color::LightGreen),
        (1, ..) => ("1 conflict ".to_string(), Color::LightRed),
        (n, ..) => (format!("{n} conflicts "), Color::LightRed),
    });
    let (text, color) = state.unwrap_or_default();
    let end = cols.mid.1.saturating_sub(1);
    let mut state_x = put_right(buf, cols.mid.0 + 12, area.y, end, &format!(" {text}"), Style::new().fg(color));
    // Pendant l'examen, où mènent les flèches : c'est ici, au-dessus du code,
    // qu'on apprend qu'une proposition a une suite dans un autre fichier.
    // Seulement s'il reste de quoi lire le chemin du fichier : sur un écran
    // étroit, la ligne d'état le dit seule.
    if let Some(ways) = app.review.as_ref().and_then(Review::ways).map(|ways| format!(" {ways} "))
        && state_x.saturating_sub(cols.mid.0) >= width(&ways) + WAYS_ROOM
    {
        let style = Style::new().fg(PROPOSED_FG).add_modifier(Modifier::BOLD);
        state_x = put_right(buf, cols.mid.0 + 12, area.y, state_x.saturating_sub(1), &ways, style);
    }
    title(buf, (cols.mid.0, state_x), if file.beside { "file" } else { "result" }, &file.entry.path);
}

/// Quelques blocs, sans allocation : une demande n'en porte jamais plus, et la
/// vue se copie d'une fonction à l'autre.
#[derive(Clone, Copy, Default)]
struct Segs {
    list: [usize; MAX_BLOCKS],
    len: usize,
}

impl Segs {
    fn of(segs: impl Iterator<Item = usize>) -> Segs {
        let mut found = Segs::default();
        for seg in segs.take(MAX_BLOCKS) {
            found.list[found.len] = seg;
            found.len += 1;
        }
        found
    }

    fn has(&self, seg: usize) -> bool {
        self.list[..self.len].contains(&seg)
    }
}

#[derive(Clone, Copy)]
struct View {
    wrap: bool,
    mode: Mode,
    syntax: bool,
    /// Sélection en cours, et le curseur qui en tient l'autre bout.
    pick: Option<(Pick, usize, usize)>,
    /// Blocs que le modèle tient, et l'image du sablier.
    working: Option<(Segs, usize)>,
    plain: bool,
    /// Blocs dont la proposition attend son sort, s'ils sont dans ce fichier.
    proposed: Segs,
}

/// Fonds des blocs, selon que la coloration syntaxique est active.
#[derive(Clone, Copy)]
struct Palette {
    pending: Ladder,
    simple: Ladder,
    taken: Ladder,
    dropped: Ladder,
    manual: Color,
    proposed: Ladder,
}

/// Les trois niveaux d'une teinte : le bloc tout entier, la ligne qu'un côté a
/// changée, et les mots qui y diffèrent. Le bloc reste ainsi visible d'un bout à
/// l'autre, et l'œil va à ce qui a bougé.
#[derive(Clone, Copy)]
struct Ladder {
    block: Color,
    line: Color,
    word: Color,
}

impl Palette {
    fn new(syntax: bool) -> Palette {
        let tones = if syntax { SYNTAX_TONES } else { TONES };
        let dropped = Ladder { block: IGNORED_BG, line: IGNORED_LINE, word: IGNORED_WORD };
        match syntax {
            true => Palette {
                pending: Ladder { block: tones.del, line: tones.del, word: tones.del_mark },
                simple: Ladder { block: SIMPLE_SYNTAX_BG, line: SIMPLE_LINE_SYNTAX, word: SIMPLE_WORD_SYNTAX },
                taken: Ladder { block: tones.add, line: LINE_ADD_SYNTAX, word: tones.add_mark },
                dropped,
                manual: MANUAL_SYNTAX_BG,
                proposed: Ladder { block: PROPOSED_SYNTAX_BG, line: PROPOSED_LINE_SYNTAX, word: PROPOSED_WORD_SYNTAX },
            },
            false => Palette {
                pending: Ladder { block: tones.del, line: tones.del, word: tones.del_mark },
                simple: Ladder { block: SIMPLE_BG, line: SIMPLE_LINE, word: SIMPLE_WORD },
                taken: Ladder { block: tones.add, line: LINE_ADD, word: tones.add_mark },
                dropped,
                manual: MANUAL_BG,
                proposed: Ladder { block: PROPOSED_BG, line: PROPOSED_LINE, word: PROPOSED_WORD },
            },
        }
    }
}

/// Colonne d'une rangée.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Column {
    Side(Side),
    Result,
}

/// Fond d'une ligne dans une colonne, et fond des mots qui y diffèrent : rouge
/// tant que le conflit attend, ocre s'il se fusionne mot à mot, vert pour ce qui
/// est pris, gris pour ce qui est écarté. Le bloc entier porte sa teinte, pour
/// qu'on voie où il commence et où il finit ; dans un conflit, la ligne que cette
/// colonne a changée monte d'un ton, et les mots qui y diffèrent d'un ton encore.
fn tone(seg: &Segment, column: Column, palette: Palette, simple: bool, touched: bool, proposed: bool) -> Option<(Color, Color)> {
    // Hors d'un conflit, tout le bloc est le changement : il n'y a rien à détacher.
    let level = |ladder: Ladder| match seg.kind == Kind::Conflict && touched {
        true => (ladder.line, ladder.word),
        false => (ladder.block, ladder.block),
    };
    // Une proposition à l'examen teinte le bloc entier : rien n'y est encore
    // pris ni écarté, et le résultat porte le ton de fond, d'un bout à l'autre.
    if proposed {
        return match column {
            Column::Result => Some((palette.proposed.block, palette.proposed.block)),
            // Une modification proposée dans un fichier d'à côté : à gauche,
            // les lignes qu'elle remplace portent la même teinte.
            Column::Side(Side::Left) if seg.kind == Kind::Manual => Some((palette.proposed.block, palette.proposed.block)),
            Column::Side(side) => seg.changed(side).then(|| level(palette.proposed)),
        };
    }
    let pending = level(if simple { palette.simple } else { palette.pending });
    match column {
        Column::Side(side) => seg.changed(side).then(|| match seg.state(side) {
            State::Pending => pending,
            State::Applied => level(palette.taken),
            State::Ignored => level(palette.dropped),
        }),
        Column::Result => match seg.kind {
            Kind::Equal => None,
            Kind::Manual => Some((palette.manual, palette.manual)),
            _ if seg.pending() => Some(pending),
            _ if [Side::Left, Side::Right].iter().any(|&side| seg.changed(side) && seg.state(side) == State::Applied) => Some(level(palette.taken)),
            _ => Some(level(palette.dropped)),
        },
    }
}

/// Nombre de lignes d'écran qu'occupe un texte de `len` caractères replié dans `room`.
fn parts(len: usize, room: usize) -> usize {
    len.div_ceil(room.max(1)).max(1)
}

/// Ce qu'une colonne montre sur une rangée : le numéro de la ligne, son texte
/// affiché et ses teintes.
type Content<'a> = Option<(usize, &'a str, &'a [Tint])>;

/// Dessine une rangée d'une colonne, de `x0` à `end`, le code commençant en `code_x`.
#[allow(clippy::too_many_arguments)]
fn draw_cell(
    buf: &mut Buffer,
    (x0, code_x, end): (u16, u16, u16),
    y: u16,
    content: Content,
    bg: Option<(Color, Color)>,
    marks: &[std::ops::Range<usize>],
    (skip, part): (usize, usize),
) {
    let area = Rect::new(x0, y, end - x0, 1);
    let Some((number, text, tints)) = content else {
        // Rien en face dans cette colonne.
        buf.set_style(area, Style::new().bg(VOID_BG));
        return;
    };
    if let Some((bg, _)) = bg {
        buf.set_style(area, Style::new().bg(bg));
    }
    if part == 0 {
        let num_w = (code_x - x0 - 1) as usize;
        put(buf, x0, y, code_x, &format!("{number:>num_w$}"), Style::new().fg(DIM));
    } else if skip >= text.chars().count() {
        // Une autre colonne est plus longue : il ne reste ici que le fond.
        return;
    }
    put_tinted(buf, (code_x, y, end), text, tints, skip, (marks, bg.map_or(Color::Reset, |(_, mark)| mark)));
}

/// Ce que le dessin du document apprend à l'écran.
struct Drawn {
    /// Pour chaque ligne du corps : la rangée montrée, et le rang de la ligne
    /// d'écran dans cette rangée.
    lines: Vec<(usize, usize)>,
    /// Le code est replié.
    wrap: bool,
    /// Colonne où commence le code du résultat.
    code_x: u16,
    /// Où poser le curseur du terminal, quand c'est à lui de le montrer.
    caret: Option<(u16, u16)>,
}

/// Dessine le document.
fn draw_sheet(buf: &mut Buffer, sheet: &mut Sheet, body: Rect, cols: Columns, view: View) -> Drawn {
    let most = sheet.doc.ours.len().max(sheet.doc.theirs.len()).max(sheet.doc.lines().count());
    let num_w = most.to_string().len().max(3) as u16;
    // Dans chaque colonne : le numéro de ligne, une espace, puis le code.
    let code = num_w + 1;
    let (left_x, mid_x, right_x) = (cols.left.0 + code, cols.mid.0 + code, cols.right.0 + code);
    let room = |x: u16, end: u16| end.saturating_sub(x) as usize;
    // Sans colonne de droite, rien n'y limite le repli.
    let right_room = if cols.two { usize::MAX } else { room(right_x, cols.right.1) };
    let (left_room, mid_room) = (room(left_x, cols.left.1), room(mid_x, cols.mid.1));
    // Trop étroit, le code ne se replie pas.
    let wrap = view.wrap && left_room.min(mid_room).min(right_room) >= MIN_WRAP;
    let height = body.height as usize;

    sheet.settle_cursor(view.mode);
    let cursor_cell = edit::cell(sheet.line().unwrap_or(""), sheet.col);
    // De côté, la vue suit le curseur ; replié, le code ne défile plus.
    if wrap {
        sheet.x = 0;
    } else if cursor_cell < sheet.x {
        sheet.x = cursor_cell;
    } else if cursor_cell >= sheet.x + mid_room {
        sheet.x = cursor_cell + 1 - mid_room;
    }

    // Hauteur d'une rangée : celle de sa colonne la plus longue. La ligne du
    // curseur compte la cellule qui suit son dernier caractère.
    let doc = &sheet.doc;
    let cursor_row = sheet.row;
    let row_height = |row: &Row| {
        if !wrap {
            return 1;
        }
        let seg = &doc.segs[row.seg];
        let len = |text: Option<&String>| text.map_or(0, |text| edit::shown(text).chars().count());
        let left = len(seg.left.clone().nth(row.line).and_then(|i| doc.ours.get(i)));
        let right = len(seg.right.clone().nth(row.line).and_then(|i| doc.theirs.get(i)).filter(|_| !cols.two));
        let mid = len(seg.lines.get(row.line)) + usize::from(row.row == cursor_row);
        parts(left, left_room).max(parts(mid, mid_room)).max(parts(right, right_room))
    };

    // De haut en bas, la vue suit le curseur en gardant un peu de marge.
    let rows = doc.rows();
    let mut top = sheet.top.min(rows.saturating_sub(1));
    if cursor_row < top + SCROLL_MARGIN {
        top = cursor_row.saturating_sub(SCROLL_MARGIN);
    }
    let target = (cursor_row + SCROLL_MARGIN).min(rows.saturating_sub(1));
    let heights: Vec<usize> = doc.walk(top).take(target + 1 - top.min(target)).map(|row| row_height(&row)).collect();
    let mut used: usize = heights.iter().sum();
    for row_h in &heights {
        if used <= height || top >= cursor_row {
            break;
        }
        used -= row_h;
        top += 1;
    }
    sheet.top = top;

    // Les teintes des lignes à l'écran, et de celles qui les précèdent.
    let shown: Vec<Row> = sheet.doc.walk(top).take(height).collect();
    let upto = |pick: fn(&Segment) -> std::ops::Range<usize>| {
        shown.iter().filter_map(|row| pick(&sheet.doc.segs[row.seg]).nth(row.line)).max().map_or(0, |line| line + 1)
    };
    let (left_upto, right_upto) = (upto(|seg| seg.left.clone()), upto(|seg| seg.right.clone()));
    let mid_upto = shown.iter().filter_map(|row| row.number).max().map_or(0, |line| line + 1);
    let from = sheet.tints[0].len();
    sheet.tints[0].extend(left_upto, sheet.doc.ours.iter().skip(from).map(String::as_str));
    let from = sheet.tints[1].len();
    sheet.tints[1].extend(mid_upto, sheet.doc.lines().skip(from));
    let from = sheet.tints[2].len();
    sheet.tints[2].extend(right_upto, sheet.doc.theirs.iter().skip(from).map(String::as_str));

    let doc = &sheet.doc;
    // Ce que chaque colonne d'un conflit visible a changé par rapport à la base,
    // et s'il se fusionne mot à mot. Un seul calcul par bloc, et seulement pour
    // ceux qu'on montre.
    let mut studied: Vec<(usize, bool, [Touched; 3])> = Vec::new();
    let mut tried = None;
    for row in &shown {
        if tried != Some(row.seg) {
            tried = Some(row.seg);
            if doc.segs[row.seg].kind == Kind::Conflict {
                let simple = doc.segs[row.seg].pending() && doc.simple(row.seg).is_some();
                let columns = [Some(Side::Left), None, Some(Side::Right)].map(|side| doc.touched(row.seg, side));
                studied.push((row.seg, simple, columns));
            }
        }
    }
    let palette = Palette::new(view.syntax);
    let dim = Style::new().fg(DIM);
    let current_seg = sheet.pos().seg;
    let (mut y, bottom) = (body.y, body.bottom());
    let mut lines: Vec<(usize, usize)> = Vec::new();
    let mut caret = None;
    for row in &shown {
        if y >= bottom {
            break;
        }
        let seg = &doc.segs[row.seg];
        let left = seg.left.clone().nth(row.line);
        let right = seg.right.clone().nth(row.line);
        let left_text = left.map(|line| edit::shown(&doc.ours[line]));
        let right_text = right.map(|line| edit::shown(&doc.theirs[line]));
        let mid_text = row.number.map(|_| edit::shown(&seg.lines[row.line]));
        let on_cursor = row.row == sheet.row;
        // Le bloc où se trouve le curseur ressort : c'est lui que les touches règlent.
        let bar = if row.seg == current_seg && seg.kind != Kind::Equal { Style::new().fg(ACCENT) } else { dim };
        let studied = studied.iter().find(|(seg, ..)| *seg == row.seg);
        let easy = studied.is_some_and(|(_, simple, _)| *simple);
        let proposed = view.proposed.has(row.seg);
        // Le bloc que le modèle tient : les deux côtés gardent leurs couleurs,
        // le résultat prend déjà celle de la proposition qui y arrivera, et tout
        // s'efface d'un ton le temps de l'attente.
        let working = view.working.is_some_and(|(segs, _)| segs.has(row.seg));
        // Ce que cette rangée a changé dans chaque colonne, et la ligne de la
        // base qu'elle remplace : de quoi n'en teinter que les mots qui diffèrent.
        let touched = |column: usize| -> (bool, &[String], Option<usize>) {
            let Some((_, _, columns)) = studied else { return (true, &[], None) };
            let known = &columns[column];
            (known.lines.get(row.line).copied().unwrap_or(false), &seg.base, known.facing.get(row.line).copied().flatten())
        };
        let marks = |column: usize, text: &str| -> Vec<std::ops::Range<usize>> {
            match touched(column) {
                (true, base, Some(line)) => word_marks(&edit::shown(&base[line]), text),
                _ => Vec::new(),
            }
        };
        for part in 0..row_height(row) {
            if y >= bottom {
                break;
            }
            let skip = |room: usize| if wrap { part * room } else { sheet.x };
            let content = |line: Option<usize>, text: &'_ Option<String>, tints: usize| -> Option<(usize, String, Vec<Tint>)> {
                Some((line? + 1, text.clone()?, sheet.tints[tints].get(line?).to_vec()))
            };
            let side = |buf: &mut Buffer, at: (u16, u16, u16), content: Option<(usize, String, Vec<Tint>)>, column: Column, skip: usize| {
                let at_column = if column == Column::Side(Side::Left) { 0 } else { 2 };
                let marks = content.as_ref().map(|(_, text, _)| marks(at_column, text)).unwrap_or_default();
                let content = content.as_ref().map(|(number, text, tints)| (*number, text.as_str(), tints.as_slice()));
                let bg = tone(seg, column, palette, easy, touched(at_column).0, proposed);
                draw_cell(buf, at, y, content, bg, &marks, (skip, part));
            };
            side(buf, (cols.left.0, left_x, cols.left.1), content(left, &left_text, 0), Column::Side(Side::Left), skip(left_room));
            if !cols.two {
                side(buf, (cols.right.0, right_x, cols.right.1), content(right, &right_text, 2), Column::Side(Side::Right), skip(right_room));
            }
            let mid = (mid_x, y, cols.mid.1);
            let mid_marks = mid_text.as_deref().map(|text| marks(1, text)).unwrap_or_default();
            let mid_bg = tone(seg, Column::Result, palette, easy, touched(1).0, proposed || working).or(on_cursor.then_some((SEL_BG, SEL_BG)));
            // Ce qu'une sélection prend passe devant les mots qui diffèrent :
            // pendant qu'on la pose, c'est elle qu'on regarde.
            let taken = view.pick.zip(mid_text.as_deref()).and_then(|((pick, row_at, col), text)| {
                pick.marked(row.row, (row_at, col), text.chars().count()).map(|range| vec![range])
            });
            let (mid_marks, mid_bg) = match taken {
                Some(marks) => (marks, Some((mid_bg.map_or(Color::Reset, |(bg, _)| bg), SELECT_BG))),
                None => (mid_marks, mid_bg),
            };
            let mid_content = content(row.number, &mid_text, 1);
            match &mid_content {
                Some((number, text, tints)) => {
                    draw_cell(buf, (cols.mid.0, mid_x, cols.mid.1), y, Some((*number, text, tints)), mid_bg, &mid_marks, (skip(mid_room), part));
                    if on_cursor && part == 0 {
                        buf.set_style(Rect::new(cols.mid.0, y, num_w, 1), Style::new().fg(Color::White));
                    }
                    if let Some(find) = &sheet.find {
                        for (start, len, current) in find.on(*number - 1) {
                            let bg = if current { FIND_CURRENT_BG } else { FIND_BG };
                            mark_span(buf, mid, skip(mid_room), (start, start + len), Style::new().fg(Color::Black).bg(bg));
                        }
                    }
                }
                None => draw_cell(buf, (cols.mid.0, mid_x, cols.mid.1), y, None, None, &[], (0, part)),
            }
            // Le curseur : un pavé peint sur le caractère en mode normal ; en
            // insertion, c'est celui du terminal, une barre posée là où le
            // caractère s'écrira.
            let cursor_part = if wrap { cursor_cell / mid_room.max(1) } else { 0 };
            if on_cursor && part == cursor_part && cursor_cell >= skip(mid_room) {
                let before: String = mid_text.as_deref().unwrap_or("").chars().skip(skip(mid_room)).take(cursor_cell - skip(mid_room)).collect();
                let x = mid_x + width(&before);
                if x < cols.mid.1 {
                    match view.mode {
                        Mode::Insert => caret = Some((x, y)),
                        Mode::Normal => buf.set_style(Rect::new(x, y, 1, 1), Style::new().fg(Color::Black).bg(Color::Gray)),
                    }
                }
            }
            // Pendant que le modèle tient le bloc, un sablier à la place des
            // flèches : elles ne feraient rien, le résultat est en lecture seule.
            if let Some((_, frame)) = view.working.filter(|_| working)
                && part == 0
                && row.line == 0
            {
                let turning = match view.plain {
                    true => SPIN_PLAIN[frame % SPIN_PLAIN.len()],
                    false => SPIN[frame % SPIN.len()],
                };
                let style = Style::new().fg(PROPOSED_FG).add_modifier(Modifier::BOLD);
                put(buf, cols.left_gutter, y, cols.left_gutter + 1, turning, style);
                if !cols.two {
                    put(buf, cols.right_gutter, y, cols.right_gutter + 1, turning, style);
                }
            }
            // Les flèches, sur la première ligne du bloc, du côté qui a changé.
            if part == 0 && row.line == 0 && !working {
                for (side, x, arrow) in [(Side::Left, cols.left_gutter, TAKE_LEFT), (Side::Right, cols.right_gutter, TAKE_RIGHT)] {
                    // À côté des conflits, la flèche de gauche remet nos lignes :
                    // elle se montre dès que le fichier en diffère.
                    let shown = match cols.two {
                        true => side == Side::Left && seg.kind != Kind::Equal,
                        false => seg.changed(side),
                    };
                    if shown {
                        let style = match seg.state(side) {
                            // Une retouche n'a pris aucun côté : la flèche s'offre, sans plus.
                            _ if cols.two && seg.kind == Kind::Manual => dim,
                            State::Pending if easy => Style::new().fg(Color::Yellow),
                            State::Pending => Style::new().fg(Color::LightYellow).add_modifier(Modifier::BOLD),
                            State::Applied => Style::new().fg(Color::LightGreen),
                            State::Ignored => dim,
                        };
                        put(buf, x, y, x + 1, arrow, style);
                    }
                }
            }
            put(buf, cols.left_bar, y, cols.left_bar + 1, "│", bar);
            if !cols.two {
                put(buf, cols.right_bar, y, cols.right_bar + 1, "│", bar);
            }
            // Le bloc qu'on ne peut plus toucher s'efface un peu, le temps que
            // le modèle réponde.
            if working {
                let width = cols.right.1.saturating_sub(cols.left.0);
                buf.set_style(Rect::new(cols.left.0, y, width, 1), Style::new().add_modifier(Modifier::DIM));
            }
            lines.push((row.row, part));
            y += 1;
        }
    }
    // Sous la dernière rangée, les filets continuent jusqu'en bas.
    for y in y..bottom {
        put(buf, cols.left_bar, y, cols.left_bar + 1, "│", dim);
        if !cols.two {
            put(buf, cols.right_bar, y, cols.right_bar + 1, "│", dim);
        }
    }
    Drawn { lines, wrap, code_x: mid_x, caret }
}

/// Ligne d'état : le mode, la place du curseur et ce qu'on peut faire du bloc où
/// il se trouve. Une question ou la recherche en cours prennent sa place.
fn draw_status(buf: &mut Buffer, app: &App, area: Rect) {
    let base = Style::new().bg(PANEL_BG);
    for x in area.left()..area.right() {
        buf[(x, area.y)].reset();
    }
    buf.set_style(area, base);
    let end = area.right() - 1;
    if let Some(confirm) = app.confirm {
        let unsaved = app.files.iter().filter(|file| file.sheet().is_some_and(|sheet| sheet.dirty)).count();
        let lost = if unsaved == 1 { "1 result is not saved".to_string() } else { format!("{unsaved} results are not saved") };
        let owed = app.sheet().map(|sheet| sheet.owed.join(", ")).unwrap_or_default();
        let ask = match confirm {
            Confirm::Quit => format!("{lost}. Quit and lose them? y: quit, any other key: stay"),
            Confirm::Reload => format!("{lost}. Read again from git and lose them? y: reload, any other key: stay"),
            Confirm::Stage => format!("The change this result needed in {owed} was refused. Stage it all the same? y: stage, any other key: stay"),
        };
        put(buf, area.x + 1, area.y, end, &ask, base.fg(Color::Yellow).add_modifier(Modifier::BOLD));
        return;
    }
    // Le fichier à ouvrir à côté se choisit là où se cherche un motif.
    if let Some(query) = app.prompt.as_ref().filter(|_| app.asking == Asking::Open) {
        let found = match app.picker.as_ref().map_or(0, |picker| picker.found.len()) {
            0 => "no file".to_string(),
            1 => "1 file".to_string(),
            count => format!("{count} files"),
        };
        draw_find_bar(buf, area, "open:", query, true, &format!("{found} · Enter opens · Esc gives it up"));
        return;
    }
    // Une consigne pour le modèle s'écrit là où se cherche un motif.
    if let Some(note) = app.prompt.as_ref().filter(|_| app.asking == Asking::Note) {
        draw_find_bar(buf, area, "note for the model:", note, true, "Enter asks · Esc gives it up");
        return;
    }
    // Le modèle travaille : ce qu'il fait, et depuis quand.
    if let Some(pending) = &app.pending {
        let ask = &pending.ask;
        let about = match ask.blocks {
            1 => String::new(),
            blocks => format!(" about {blocks} conflicts"),
        };
        let text = format!("asking {}{about} · {} · {}s · Alt+R its reasoning · Esc gives it up", ask.model, ask.doing, ask.waited());
        put(buf, area.x + 1, area.y, end, &text, base.fg(ACCENT).add_modifier(Modifier::BOLD));
        return;
    }
    // Une proposition attend son sort : rien n'est décidé tant qu'on n'a pas répondu.
    if let Some(review) = &app.review {
        let several = review.several();
        let (rank, of) = review.position();
        let mut text = match review.follow() {
            // Une modification faite ailleurs : son fichier, et sa taille.
            Some(follow) => {
                let (added, removed) = follow.edit.size();
                format!("elsewhere {rank}/{of} · {} +{added} −{removed} · Enter keeps · Esc refuses · e why", follow.edit.path)
            }
            None => {
                let mut text = match review.count() {
                    1 => "proposal".to_string(),
                    count => format!("proposal {}/{count}", review.rank()),
                };
                // À plusieurs, la ligne dit d'abord lequel on regarde, et se fait
                // brève : il y a plus de touches à rappeler dans la même largeur.
                let confidence = &review.item().proposal.confidence;
                match (confidence.is_empty(), several) {
                    (true, _) => {}
                    (false, false) => text.push_str(&format!(" ({confidence} confidence)")),
                    (false, true) => text.push_str(&format!(" ({confidence})")),
                }
                // Ce qu'elle demande ailleurs et ce qu'elle laisse à vérifier se
                // disent avant qu'on la garde, pas après.
                match review.follows_of_item().count() {
                    0 => {}
                    asks => text.push_str(&format!(" · +{asks} elsewhere")),
                }
                let why = if review.item().proposal.notes.is_empty() { "e why" } else { "e why, and what to check" };
                let ideas = review.count() > 1;
                match several {
                    false => {
                        text.push_str(&format!(" · Enter keeps it · Esc refuses · {why}"));
                        if ideas {
                            text.push_str(" · Tab another idea");
                        }
                    }
                    true => {
                        text = format!("block {rank}/{of} · {text} · Enter keeps · Esc refuses · {why}");
                        if ideas {
                            text.push_str(" · Tab idea");
                        }
                    }
                }
                text
            }
        };
        if several {
            text.push_str(" · ← → n N others · Alt+Enter keeps all");
        }
        put(buf, area.x + 1, area.y, end, &text, base.fg(PROPOSED_FG).add_modifier(Modifier::BOLD));
        return;
    }
    if let Some((query, editing, current, count)) = app.shown_find()
        && (editing || app.mode == Mode::Normal)
    {
        draw_find_bar(buf, area, "find:", query, editing, &find_status(query, current, count));
        return;
    }
    // Une sélection en cours a son propre nom et sa propre couleur : on n'est
    // plus tout à fait en mode normal.
    let (name, badge) = match (&app.pick, app.mode) {
        (Some(pick), _) if pick.lines => ("V-LINE", Color::LightMagenta),
        (Some(_), _) => ("VISUAL", Color::LightMagenta),
        (None, Mode::Insert) => (Mode::Insert.label(), Color::LightGreen),
        (None, mode) => (mode.label(), ACCENT),
    };
    let mut x = put(buf, area.x, area.y, end, &format!(" {name} "), Style::new().fg(Color::Black).bg(badge).add_modifier(Modifier::BOLD));
    let help_x = put_right(buf, x, area.y, end, "? help", base.fg(DIM));
    let end = help_x.saturating_sub(2);
    let Some(sheet) = app.sheet() else { return };
    let pos = sheet.pos();
    let place = match sheet.line() {
        Some(_) => format!("{}:{}", sheet.doc.line_number(pos) + 1, sheet.col + 1),
        None => "-".to_string(),
    };
    x = put(buf, x + 1, area.y, end, &place, base.fg(DIM));
    if let Some(key) = app.keys.pending() {
        x = put(buf, x + 2, area.y, end, &key.to_string(), base.fg(Color::Yellow));
    }
    if app.mode == Mode::Insert {
        put(buf, x + 3, area.y, end, "Esc: back to normal mode", base.fg(DIM));
        return;
    }
    let Some(seg) = sheet.doc.segs.get(pos.seg) else { return };
    let (what, keys) = match seg.kind {
        Kind::Equal => return,
        // Un conflit que `m` règle de lui-même : les deux côtés ont changé des mots différents.
        Kind::Conflict if seg.pending() && sheet.doc.simple(pos.seg).is_some() => {
            ("simple conflict", "m merge   > ours   < theirs   Space keep as is")
        }
        Kind::Conflict if seg.pending() => ("conflict", "> ours   < theirs   Space keep as is"),
        Kind::Conflict => ("conflict, settled", "> ours   < theirs"),
        // À côté des conflits : ce qui diffère de HEAD, par la fusion ou par nous.
        Kind::Manual if app.beside() => ("edited by hand", "> puts ours back   < the file on disk"),
        _ if app.beside() => ("differs from ours", "> puts ours back   < the file on disk"),
        Kind::Left => ("changed by ours", "> ours   < theirs"),
        Kind::Right => ("changed by theirs", "> ours   < theirs"),
        Kind::Both => ("same change on both sides", "> ours   < theirs"),
        Kind::Manual => ("edited by hand", "> puts back the original"),
    };
    let color = if seg.pending() { Color::LightRed } else { Color::Gray };
    x = put(buf, x + 3, area.y, end, what, base.fg(color).add_modifier(Modifier::BOLD));
    put(buf, x + 3, area.y, end, keys, base.fg(DIM));
}

/// Raccourcis du panneau d'aide : (touches, effet). Sans touche : un titre.
/// Panneau des raisons d'une proposition : pourquoi ces lignes, ce qu'il reste à
/// vérifier ailleurs, les autres idées, et ce que le modèle a regardé pour le
/// dire. C'est de quoi juger sans relire tout le dépôt.
fn draw_why(buf: &mut Buffer, area: Rect, review: &Review) {
    let (proposal, chosen) = (&review.item().proposal, review.item().idea);
    let room = (area.width.saturating_sub(10)).min(80) as usize;
    // Chaque ligne : son retrait, et si c'est un titre.
    let mut lines: Vec<(bool, String)> = Vec::new();
    let title = |lines: &mut Vec<(bool, String)>, text: &str| {
        if !lines.is_empty() {
            lines.push((false, String::new()));
        }
        lines.push((true, text.to_string()));
    };
    let idea = chosen.and_then(|at| proposal.ideas.get(at));
    let what = match idea {
        Some(idea) => format!("{} · {}/{}", idea.label, review.rank(), review.count()),
        None => format!("the model's own proposal · 1/{}", review.count()),
    };
    lines.push((true, what));
    lines.extend(fold(proposal.why(chosen), room).into_iter().map(|line| (false, line)));
    if !proposal.notes.is_empty() {
        title(&mut lines, "To check");
        for note in &proposal.notes {
            for (at, line) in fold(note, room - 2).into_iter().enumerate() {
                lines.push((false, format!("{} {line}", if at == 0 { "·" } else { " " })));
            }
        }
    }
    // Ce qu'elle demande ailleurs, et ce qu'on en a déjà décidé.
    let asks: Vec<&Follow> = review.follows_of_item().collect();
    if !asks.is_empty() {
        title(&mut lines, "Elsewhere");
        for follow in asks {
            let (added, removed) = follow.edit.size();
            let fate = match follow.verdict {
                Verdict::Open => "to judge",
                Verdict::Kept => "kept",
                Verdict::Refused => "refused",
            };
            lines.push((false, format!("· {} +{added} −{removed} · {fate}", follow.edit.path)));
            lines.extend(fold(&follow.edit.why, room - 2).into_iter().filter(|line| !line.is_empty()).map(|line| (false, format!("  {line}"))));
        }
    }
    if !proposal.ideas.is_empty() {
        title(&mut lines, "Other ideas · Tab");
        for (at, other) in proposal.ideas.iter().enumerate() {
            let here = chosen == Some(at);
            lines.push((false, format!("{} {}", if here { "›" } else { " " }, other.label)));
        }
    }
    if !proposal.looked.is_empty() {
        title(&mut lines, &format!("{} looked at", proposal.model));
        for step in proposal.looked.iter().take(8) {
            lines.push((false, format!("· {}", tail(step, room as u16 - 2))));
        }
    }
    let w = (room as u16 + 6).min(area.width);
    let h = (lines.len() as u16 + 2).min(area.height);
    let panel = Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h);
    draw_panel(buf, panel, " Why the model proposes this ", " Enter keeps it · Esc closes ");
    let base = Style::new().bg(PANEL_BG);
    let (x0, right) = (panel.x + 3, panel.right() - 1);
    for (at, (title, text)) in lines.iter().enumerate().take(h.saturating_sub(2) as usize) {
        let style = match title {
            true => base.fg(PROPOSED_FG).add_modifier(Modifier::BOLD),
            false => base,
        };
        put(buf, x0, panel.y + 1 + at as u16, right, text, style);
    }
}

/// Le journal d'une demande au modèle : ce qu'il se dit à mesure qu'il le pense,
/// les outils qu'il appelle et ce qu'ils rendent, ce que chaque aller-retour a
/// coûté, et ce qui a mis fin à la demande. Il suit ce qui s'écrit tant qu'on ne
/// remonte pas. Rend le nombre de lignes remontées, borné à ce qu'il y a à lire.
fn draw_trace(buf: &mut Buffer, area: Rect, journal: &Journal, live: bool, back: usize, plain: bool) -> usize {
    /// Le ton d'une ligne du journal.
    #[derive(Clone, Copy)]
    enum Tone {
        Title,
        Thought,
        Plain,
        Dim,
        Good,
        Bad,
    }
    let w = area.width.saturating_sub(6).clamp(30.min(area.width), 118);
    let h = area.height.saturating_sub(2).clamp(5.min(area.height), 60);
    let room = (w.saturating_sub(7)).max(10) as usize;
    let (arrow, mark, again, bar) = match plain {
        true => ("->", "*", "~", "|"),
        false => ("→", "✓", "↻", "┊"),
    };
    let mut lines: Vec<(Tone, String)> = Vec::new();
    for entry in &journal.entries {
        match entry {
            Entry::Round(round) => {
                if !lines.is_empty() {
                    lines.push((Tone::Plain, String::new()));
                }
                lines.push((Tone::Title, format!("Round {round}")));
            }
            // Ce qu'il se dit, en retrait derrière un filet : on le distingue
            // d'un coup d'œil de ce qu'il répond.
            Entry::Thinking(text) => {
                lines.extend(fold(text.trim(), room - 2).into_iter().map(|line| (Tone::Thought, format!("{bar} {line}"))));
            }
            Entry::Said(text) => lines.extend(fold(text.trim(), room).into_iter().map(|line| (Tone::Plain, line))),
            Entry::Tool { what, got } => {
                lines.push((Tone::Plain, format!("{arrow} {what}")));
                if !got.is_empty() {
                    lines.push((Tone::Dim, format!("   {}", tail(got, room as u16 - 3))));
                }
            }
            Entry::Proposed(text) => match text.starts_with("sent back") {
                true => lines.extend(fold(text, room - 2).into_iter().map(|line| (Tone::Bad, format!("{again} {line}")))),
                false => lines.push((Tone::Good, format!("{mark} {text}"))),
            },
            Entry::Nudged(text) => lines.extend(fold(&format!("asked again: {text}"), room - 2).into_iter().map(|line| (Tone::Dim, format!("{again} {line}")))),
            Entry::Spent { input, output, stop } => {
                let spent = match (input, output) {
                    (0, 0) => stop.clone(),
                    _ => format!("{input} tokens in · {output} out · {stop}"),
                };
                lines.push((Tone::Dim, format!("   {spent}")));
            }
            Entry::Ended(text) => {
                lines.push((Tone::Plain, String::new()));
                let tone = if text.ends_with("proposed") { Tone::Good } else { Tone::Bad };
                lines.extend(fold(&format!("End: {text}"), room).into_iter().map(|line| (tone, line)));
            }
        }
    }
    if lines.is_empty() {
        lines.push((Tone::Dim, "Waiting for the first words of the model…".to_string()));
    }
    let inner = h.saturating_sub(2) as usize;
    let most = lines.len().saturating_sub(inner);
    let back = back.min(most);
    let panel = Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h);
    let title = match live {
        true => format!(" The model at work · {} ", journal.model),
        false => format!(" The last request · {} ", journal.model),
    };
    let hint = match back {
        0 => " j k scroll · Esc closes ",
        _ => " j k scroll · G follows the end · Esc closes ",
    };
    draw_panel(buf, panel, &title, hint);
    let base = Style::new().bg(PANEL_BG);
    let (x0, right) = (panel.x + 3, panel.right() - 1);
    for (at, (tone, text)) in lines.iter().skip(most - back).take(inner).enumerate() {
        let style = match tone {
            Tone::Title => base.fg(PROPOSED_FG).add_modifier(Modifier::BOLD),
            Tone::Thought => base.fg(DIM).add_modifier(Modifier::ITALIC),
            Tone::Plain => base,
            Tone::Dim => base.fg(DIM),
            Tone::Good => base.fg(Color::LightGreen).add_modifier(Modifier::BOLD),
            Tone::Bad => base.fg(Color::LightRed).add_modifier(Modifier::BOLD),
        };
        put(buf, x0, panel.y + 1 + at as u16, right, text, style);
    }
    back
}

/// Coupe un texte en lignes qui tiennent dans la largeur, aux espaces.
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

const SHORTCUTS: &[(&str, &str)] = &[
    ("", "Navigation"),
    ("↑ ↓  j k", "Move the cursor; PgUp PgDn by a page; g G first / last line"),
    ("← →  h l", "Move in the line; 0 $ ^ its ends; w b e by word, or a click"),
    ("n N  } {", "Next / previous conflict · change; matches during a search"),
    ("Tab  f", "Next file, Shift+Tab: previous · f opens a file beside"),
    ("/  L", "Search the result · history of the block, or of the file"),
    ("", ""),
    ("", "Merge"),
    ("> <", "Take ours / theirs, or click » «; the other then adds up"),
    ("Space", "Keep the result as it is: the conflict is settled"),
    ("m M", "Merge a simple conflict word to word / all of the file"),
    ("Ctrl+S S R", "Write the result / and stage it (git add) · R reads git again"),
    ("", ""),
    ("", "Editing the result · Esc goes back to normal mode"),
    ("i a I A", "Insert at / after the cursor, at the line start / end"),
    ("o O  Enter", "Insert on a new line below / above; Enter: at the cursor"),
    ("dd  x", "Delete the line / the character; u undoes, Ctrl+R redoes"),
    ("yy  p P", "Copy the line · paste after / before; y> y< a side, yf path"),
    ("v  V", "Select: y copies, d cuts; > < Space m act on its blocks"),
    ("", ""),
    ("", "Model"),
    ("Alt+M N", "Ask the model, N after a note: here or selected; Shift: all"),
    ("Alt+R", "Its reasoning, live or after: tools, tokens, why it stopped"),
    ("Enter Esc", "Keep / refuse a proposal, and each change it asks elsewhere"),
    ("e Tab n N", "Why, to check · another idea · the others to judge, or ← →"),
    ("", ""),
    ("", "Other"),
    ("z  ? q", "Wrap or cut the long lines · this panel · quit"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_help_panel_fits_a_small_terminal() {
        // Trente lignes, cadre compris.
        assert!(SHORTCUTS.len() + 2 <= 30);
        // Et quatre-vingts colonnes.
        let key_w = SHORTCUTS.iter().map(|(keys, _)| width(keys)).max().unwrap();
        assert!(SHORTCUTS.iter().all(|(_, text)| key_w + 2 + width(text) + 6 <= 80));
    }

    #[test]
    fn three_columns_fill_the_width() {
        let cols = Columns::new(Rect::new(0, 0, 120, 30));
        assert_eq!((cols.left, cols.mid, cols.right), ((0, 38), (40, 80), (82, 120)));
        assert_eq!((cols.left_gutter, cols.left_bar, cols.right_bar, cols.right_gutter), (38, 39, 80, 81));
    }
}
