//! Rendu : seules les lignes visibles sont lues et dessinées, et chaque zone
//! cliquable est mémorisée pour traduire les clics en actions.

use std::ops::Range;

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

use crate::kit::Tool;
use crate::kit::history;
use crate::kit::paint::{
    ACCENT, CARD_BG, CHIP_BG, DIM, FIND_BG, FIND_CURRENT_BG, MIN_WRAP, PANEL_BG, SEL_BG, SELECT_BG, SYNTAX_TONES, TONES,
    Tones, VOID_BG, draw_find_bar, draw_flash, draw_help, draw_menu, draw_panel, draw_rows, MenuRow, draw_repo_title, find_status, mark_span,
    now_secs, put, put_right, put_tinted, relative, split_words, tail, thousands, width,
};
use crate::log::app::{App, CodeHit, DiffView, FilesState, Find, HierState, HitMap, NodeStyle, Prompt, Scope, Side};
use crate::log::diff::{DiffLine, FileEntry, LineKind, NO_LINE, inline_changes};
use crate::log::git::{Against, Head, Label, RefKind};
use crate::log::graph::{COMMIT, Cell, DOWN, LEFT, RIGHT, UP};
use crate::log::hierarchy::{Remote, Sync};

/// Une teinte par branche, attribuée à l'ouverture de sa colonne.
const PALETTE: [Color; 8] = [
    Color::LightBlue,
    Color::LightRed,
    Color::LightGreen,
    Color::LightMagenta,
    Color::LightCyan,
    Color::Red,
    Color::Green,
    Color::Magenta,
];
/// Icône d'un tag, et sa couleur.
const TAG_COLOR: Color = Color::Yellow;
const TAG_ICON: &str = "\u{f02b}";
const TAG_ICON_PLAIN: &str = "◇";
/// Fond d'un tag : un gris à peine plus clair que celui du graphe. Un tag se
/// tient en retrait, l'icône seule porte sa couleur.
const TAG_BG: Color = Color::Indexed(238);
/// Bande d'une colonne du graphe : elle relie les puces, qu'un trait ne peut pas traverser.
const LANE_BG: Color = Color::Indexed(236);
const LANE_SEL_BG: Color = Color::Indexed(240);
/// Ligne du commit de HEAD : un fond à peine relevé, en deçà de la sélection.
const HEAD_BG: Color = Color::Indexed(235);
const LANE_HEAD_BG: Color = Color::Indexed(238);
const REMOTE_BG: Color = Color::Indexed(240);
const ARROW: &str = "\u{e0b2}";
const ARROW_PLAIN: &str = "◀";
/// Puce du commit de HEAD, à la place de « ● ».
const HEAD_NODE: &str = "◉";
const COPY: &str = "\u{f0c5}";
const COPY_PLAIN: &str = "⧉";
/// Chevrons de la marge du graphe : un repli à déplier, une branche à replier.
/// Ceux de Font Awesome sont étroits : ils tiennent dans la cellule de la marge.
const FOLDED: &str = "\u{f105}";
const FOLDED_PLAIN: &str = "▸";
const UNFOLDED: &str = "\u{f107}";
const UNFOLDED_PLAIN: &str = "▾";
/// Marge du graphe : la colonne des chevrons, puis un blanc qui les détache des
/// puces de la première colonne.
const GUTTER: u16 = 2;
/// Puce d'un commit qui en range d'autres derrière lui, à la place de « ● ».
const FOLD_NODE: &str = "⊕";
/// Trait d'une branche le long de ses commits repliés, à la place de « │ ».
const FOLD_LANE: &str = "┆";
/// Branches épinglées en haut du graphe : le fond de leurs rangées, la bande
/// de leurs colonnes, et la puce creuse qui tient la place du commit resté
/// plus haut.
const PIN_BG: Color = Color::Indexed(234);
const PIN_LANE_BG: Color = Color::Indexed(237);
const PIN_NODE: &str = "○";

fn palette(index: u8) -> Color {
    PALETTE[index as usize % PALETTE.len()]
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    let buf = frame.buffer_mut();
    app.hit = HitMap::default();
    if area.width < 30 || area.height < 6 {
        put(buf, area.x, area.y, area.right(), "Window too small", Style::new());
        return;
    }

    let rule_top = area.y + 1;
    let body_y = area.y + 2;
    // Pas de pied de page : le corps descend jusqu'au bas de l'écran, sauf la ligne
    // du champ de recherche tant qu'une saisie ou une recherche est en cours.
    let searching = app.hierarchy.is_none()
        && (app.filter.is_some() || matches!(app.prompt, Some(Prompt::Input { .. })) || app.code_find().is_some());
    let body_h = area.bottom() - body_y - u16::from(searching);
    let body_bottom = body_y + body_h;
    let dim = Style::new().fg(DIM);
    let two_way = app
        .pane
        .as_ref()
        .and_then(|p| p.diff.as_ref())
        .is_some_and(|d| d.sides.is_some());
    // Colonne du séparateur vertical quand le volet est ouvert. Le diff en deux
    // colonnes prend les deux tiers de la largeur.
    let split_at = if two_way { (area.width / 3).max(24).min(area.width / 2) } else { area.width / 2 };
    // `gitchange` n'a pas de graphe : le détail prend toute la largeur.
    let changes = app.tool == Tool::Changes;
    let divider = (app.pane.is_some() && app.hierarchy.is_none() && !changes).then(|| area.x + split_at);

    for x in area.left()..area.right() {
        put(buf, x, rule_top, area.right(), "─", dim);
    }
    if let Some(x) = divider {
        for y in area.y..body_bottom {
            put(buf, x, y, area.right(), "│", dim);
        }
        put(buf, x, rule_top, area.right(), "┼", dim);
    }

    if app.hierarchy.is_some() {
        draw_hierarchy(buf, app, Rect::new(area.x, area.y, area.width, 1), Rect::new(area.x, body_y, area.width, body_h));
        draw_flash(buf, area, app.flash());
        draw_branch_panels(buf, app, Rect::new(area.x, body_y, area.width, body_h));
        if app.help {
            draw_help(buf, area, if app.tool == Tool::Changes { CHANGES_SHORTCUTS } else { SHORTCUTS });
        }
        return;
    }

    // En-tête du dépôt à gauche, puis celui du détail ; sans graphe, ils se partagent la ligne.
    let left_w = if changes { area.width / 2 } else { divider.map_or(area.width, |x| x - area.x) };
    draw_header(buf, app, Rect::new(area.x, area.y, left_w, 1));
    if !changes {
        draw_graph(buf, app, Rect::new(area.x, body_y, left_w, body_h));
    }
    let detail = if changes { Some((area.x + left_w, area.x)) } else { divider.map(|x| (x + 1, x + 1)) };
    if let Some((header_x, body_x)) = detail {
        draw_pane_header(buf, app, Rect::new(header_x, area.y, area.right() - header_x, 1));
        let body = Rect::new(body_x, body_y, area.right() - body_x, body_h);
        app.hit.pane = body;
        if app.depth() >= 3 {
            draw_diff(buf, app, body);
        } else {
            draw_files(buf, app, body);
        }
    }
    if searching {
        draw_search_bar(buf, app, Rect::new(area.x, body_bottom, area.width, 1));
    }
    if app.depth() == 4 {
        draw_full(buf, app, area);
    }
    draw_flash(buf, area, app.flash());
    if let Some(Prompt::Kind { sign }) = app.prompt {
        draw_menu(buf, Rect::new(area.x, body_y, area.width, body_h), " Search ", SEARCH_KINDS, sign);
    }
    draw_branch_panels(buf, app, Rect::new(area.x, body_y, area.width, body_h));
    if let Some(history) = &mut app.history {
        history::draw(buf, area, history, now_secs());
    }
    if app.help {
        draw_help(buf, area, if app.tool == Tool::Changes { CHANGES_SHORTCUTS } else { SHORTCUTS });
    }
}

/// Titre de l'en-tête ; un clic sur le dossier ou sur le dépôt copie son chemin
/// ou son URL. Renvoie la colonne suivante.
fn draw_title(buf: &mut Buffer, app: &mut App, x: u16, y: u16, end: u16) -> u16 {
    let (x, folder, remote) = draw_repo_title(buf, &app.repo, app.plain, (x, y, end));
    (app.hit.folder, app.hit.remote) = (Some(folder), remote);
    x
}

fn draw_header(buf: &mut Buffer, app: &mut App, area: Rect) {
    let end = area.right() - 1;
    let dim = Style::new().fg(DIM);
    let n = thousands(app.commit_count());
    let count = if app.log_error.is_some() {
        "git error".to_string()
    } else if app.log_done && app.commit_count() == 1 {
        "1 commit".to_string()
    } else if app.log_done {
        format!("{n} commits")
    } else if app.want_all {
        format!("loading… {n}")
    } else {
        format!("{n}+ commits")
    };
    // Sans graphe, il n'y a pas de commits à compter.
    let count = if app.tool == Tool::Changes { String::new() } else { count };
    let count_x = put_right(buf, area.x + 10, area.y, end, &count, dim);

    let text_end = count_x.saturating_sub(2);
    let x = draw_title(buf, app, area.x + 1, area.y, text_end);
    let head = match &app.repo.head {
        Head::Branch(name) => format!(" · HEAD on {name}"),
        Head::Detached(oid) => format!(" · detached HEAD at {}", oid.short()),
        Head::Unborn => String::new(),
    };
    let mut x = put(buf, x, area.y, text_end, &head, dim);
    // Le graphe ne part pas de toutes les branches, ou ne montre pas tous ses
    // commits : l'en-tête le rappelle.
    for note in [app.branch_note(), app.fold_note()].into_iter().flatten() {
        x = put(buf, x, area.y, text_end, &format!(" · {note}"), Style::new().fg(Color::Yellow));
    }
}

fn draw_graph(buf: &mut Buffer, app: &mut App, area: Rect) {
    // Hauteur du rendu précédent : ce que le curseur tenait pour l'écran.
    let reach = app.graph_height;
    app.graph_height = area.height as usize;
    app.hit.graph = area;
    app.hit.graph_rows.clear();
    let dim = Style::new().fg(DIM);
    let end = area.right() - 1;
    let len = app.store.len();
    app.shown_until = 0;
    if len == 0 {
        let (text, style) = match &app.log_error {
            Some(err) => (err.clone(), Style::new().fg(Color::Red)),
            None if app.log_done && app.filter.is_some() => ("No matching commits.".to_string(), dim),
            None if app.log_done && app.branch_note().is_some() => ("No commits on the branches shown.".to_string(), dim),
            None if app.log_done => ("No commits.".to_string(), dim),
            None if app.filter.is_some() => ("Searching…".to_string(), dim),
            None => ("Loading…".to_string(), dim),
        };
        put(buf, area.x + 1, area.y, end, &text, style);
        return;
    }
    // Le haut de la vue est une ligne montrée, jamais une ligne rangée dans un repli.
    app.top = app.folds.visible_at_or_above(app.top.min(len - 1));
    // Repliées, les lignes n'ont plus toutes la même hauteur : si la sélection ne
    // tient pas à l'écran, le haut de la vue descend d'une ligne et le dessin reprend.
    for _ in 0..area.height.max(1) {
        let (whole, selected_shown) = draw_graph_rows(buf, app, area);
        if app.wrap {
            if selected_shown || app.selected <= app.top {
                // Les hauteurs se comptent désormais en lignes du graphe, pas en rangées de l'écran.
                app.graph_height = whole.max(1);
                return;
            }
            app.top = app.folds.step(app.top, 1, len);
        } else {
            // Une branche de plus s'est épinglée, et le graphe a perdu une
            // rangée : le curseur qui tenait à l'écran y reste. Celui que la
            // molette avait déjà laissé hors de vue n'y est pas ramené.
            let (height, gap) = (app.graph_height, app.folds.visible_between(app.top, app.selected));
            if app.selected <= app.top || gap < height || gap >= reach {
                return;
            }
            app.top = app.folds.step(app.selected, 1 - height as isize, len);
        }
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                buf[(x, y)].reset();
            }
        }
    }
}

/// Dessine les lignes du graphe à partir du haut de la vue. Renvoie le nombre de
/// lignes montrées en entier, et si la ligne sélectionnée en fait partie.
fn draw_graph_rows(buf: &mut Buffer, app: &mut App, area: Rect) -> (usize, bool) {
    app.hit.graph_rows.clear();
    app.hit.fold_marks.clear();
    app.hit.pins.clear();
    let dim = Style::new().fg(DIM);
    let end = area.right() - 1;
    let len = app.store.len();
    // Les branches dont le commit est passé au-dessus de la vue gardent une
    // rangée en haut, une par branche ; le graphe prend ce qui reste, et jamais
    // moins des deux tiers.
    let (pins, more) = app.pinned(area.height as usize / 3, area.width as usize / 3);
    let sticky = Rect::new(area.x, area.y, area.width, pins.len() as u16);
    let area = Rect::new(area.x, area.y + sticky.height, area.width, area.height - sticky.height);
    (app.hit.graph, app.hit.pinned, app.graph_height) = (area, sticky, area.height as usize);
    // Les lignes à montrer : celles qu'un repli cache se sautent.
    let room = area.height as usize;
    let mut shown: Vec<usize> = Vec::with_capacity(room);
    let mut next = Some(app.top);
    while let Some(row) = next.filter(|_| shown.len() < room) {
        shown.push(row);
        next = Some(app.folds.step(row, 1, len)).filter(|next| *next != row);
    }
    // L'écran n'est pas plein : tout ce qui est chargé y est passé, et la
    // suite de l'historique peut encore le remplir.
    app.shown_until = if shown.len() < room { len } else { shown.last().map_or(0, |last| last + 1) };
    // Replis commencés plus haut, dont la branche longe encore ces lignes.
    let mut folded = app.folds.covering(app.top);
    let picked = app.picked_commits();
    let (chevron_shut, chevron_open) = if app.plain { (FOLDED_PLAIN, UNFOLDED_PLAIN) } else { (FOLDED, UNFOLDED) };

    let nodes = app.node_style;
    let graph_w = shown
        .iter()
        .map(|&row| {
            let cells = app.store.cells(row);
            // Le rail déborde d'une cellule à droite du commit.
            let extra = nodes != NodeStyle::Dots && cells.last().is_some_and(|c| c.bits & COMMIT != 0);
            cells.len() + usize::from(extra)
        })
        .max()
        .unwrap_or(0)
        .min(area.width as usize / 3) as u16;
    // Dans un volet étroit, le hash et l'auteur cèdent la place au message.
    let show_hash = area.width >= 60;
    let show_meta = area.width >= 90;
    let hash_x = area.x + GUTTER + graph_w + 1;
    let text_x = if show_hash { hash_x + 8 } else { hash_x };
    let now = now_secs();

    // La section épinglée se lit comme le graphe : chaque branche a sa rangée,
    // une puce creuse dans sa colonne — son commit est plus haut — et son
    // étiquette où les commits ont la leur. Les colonnes continuent dessous.
    for (index, &(_, row)) in pins.iter().enumerate() {
        let y = sticky.y + index as u16;
        buf.set_style(Rect::new(sticky.x, y, sticky.width, 1), Style::new().bg(PIN_BG));
        let lanes = app.store.cells(app.top).iter().enumerate().take(graph_w as usize).step_by(2);
        for (cell_index, cell) in lanes.filter(|(_, cell)| cell.bits & UP != 0) {
            let style = Style::new().fg(palette(cell.color)).bg(PIN_LANE_BG);
            let (glyph, style) = match pins.iter().position(|(pinned, _)| *pinned == cell_index / 2) {
                Some(rank) if rank == index => (PIN_NODE, style.add_modifier(Modifier::BOLD)),
                // Sa rangée est plus bas : la branche n'est pas encore là.
                Some(rank) if rank > index => continue,
                // Épinglée plus haut, ou sans étiquette : elle ne fait que passer.
                _ => ("│", style),
            };
            put(buf, area.x + GUTTER + cell_index as u16, y, end, glyph, style);
        }
        if let Some(labels) = app.labels.get(&app.store.oid(row)) {
            let shows = |label: &Label| label.kind != RefKind::Tag && app.shows(label);
            let color = palette(app.store.color(row));
            let (x, _) = draw_labels(buf, text_x, y, end, labels, color, app.plain, shows, None);
            // Trop de branches pour le tiers de l'écran : la dernière rangée le dit.
            if more > 0 && index + 1 == pins.len() {
                put(buf, x, y, end, &format!("+{more} more"), dim);
            }
        }
        app.hit.pins.push((Rect::new(sticky.x, y, sticky.width, 1), row));
    }

    let (mut y, bottom) = (area.y, area.bottom());
    let (mut whole, mut selected_shown) = (0, false);
    for row in shown {
        if y >= bottom {
            break;
        }
        let selected = row == app.selected;
        let oid = app.store.oid(row);
        // HEAD se repère de trois façons : le fond de sa ligne, sa puce, son étiquette.
        let head = app.labels.get(&oid).is_some_and(|labels| labels.iter().any(|label| label.is_head));
        // Un commit sélectionné par `V` : ceux de sa branche, pas les lignes des
        // branches parallèles qui s'y mêlent.
        let in_pick = picked.is_some_and(|(top, bottom, col)| (top..=bottom).contains(&row) && app.store.col(row) == col);
        let (row_bg, lane_bg) = match (in_pick, selected, head) {
            (true, ..) => (Some(SELECT_BG), LANE_SEL_BG),
            (false, true, _) => (Some(SEL_BG), LANE_SEL_BG),
            (false, false, true) => (Some(HEAD_BG), LANE_HEAD_BG),
            (false, false, false) => (None, LANE_BG),
        };
        if let Some(bg) = row_bg {
            buf.set_style(Rect::new(area.x, y, area.width, 1), Style::new().bg(bg));
        }

        // La marge : un chevron là où une branche se déplie, ou peut se replier.
        let fold = app.folds.at(row).copied();
        let chevron = match fold {
            Some(_) => Some((chevron_shut, Style::new().fg(ACCENT).add_modifier(Modifier::BOLD))),
            None if app.foldable(row) => Some((chevron_open, dim)),
            None => None,
        };
        if let Some((chevron, style)) = chevron {
            put(buf, area.x, y, end, chevron, style);
            // Le blanc qui suit le chevron en fait partie : la cible est plus large.
            app.hit.fold_marks.push((Rect::new(area.x, y, GUTTER, 1), row));
        }
        // Branches repliées qui longent cette ligne : leur trait passe en
        // pointillé, des commits s'y cachent. Sous un repli, la sienne aussi.
        let dotted: Vec<usize> = folded.iter().filter(|(last, _)| *last > row).map(|(_, col)| 2 * col).collect();
        let dotted_below: Vec<usize> = dotted.iter().copied().chain(fold.map(|fold| 2 * fold.col)).collect();

        // Ce qui n'est pas encore commité reste en retrait : puce et nom en gris.
        let grey = if selected { Color::Gray } else { DIM };
        let tint = oid.is_worktree().then_some(grey);
        let node = match (fold, head) {
            (Some(_), _) => FOLD_NODE,
            (None, true) => HEAD_NODE,
            (None, false) => "●",
        };
        let cells = app.store.cells(row);
        draw_graph_row(buf, area.x + GUTTER, y, end, cells, graph_w as usize, (nodes, node), (lane_bg, tint), &dotted);
        // Branches qui descendent vers la ligne suivante : elles longent une ligne repliée.
        let lanes: Vec<Cell> = cells.iter().take(graph_w as usize).copied().collect();
        let below = Below { area, end, bottom, row_bg, cells: &lanes, lane_bg, dotted: &dotted_below };

        let color = palette(app.store.color(row));
        let meta = app.meta(row);
        let bright = if selected { Style::new().fg(Color::White) } else { Style::new() };
        // Rangées occupées par la ligne, et si son texte y tient en entier.
        let (rows, complete) = 'line: {
            if oid.is_worktree() {
                // Ni hash, ni auteur : un nom en italique.
                put(buf, text_x, y, end, &meta.subject, Style::new().fg(grey).add_modifier(Modifier::ITALIC));
                break 'line (1, true);
            }
            if show_hash {
                let hash_style = if selected { Style::new().fg(Color::Gray) } else { dim };
                put(buf, hash_x, y, end, &oid.short(), hash_style);
            }

            let mut text_end = end;
            if show_meta {
                let author: String = meta.author.chars().take(20).collect();
                let info = format!("{author} · {}", relative(now, meta.time, false));
                let w = width(&info);
                if text_x + w + 24 < end {
                    let style = if selected { Style::new().fg(Color::Gray) } else { dim };
                    put(buf, end - w, y, end, &info, style);
                    text_end = end - w - 2;
                }
            }

            // Trop étroit, rien ne se replie : le texte n'avancerait pas.
            let wrapping = app.wrap && text_end.saturating_sub(text_x) >= 12;
            let (mut x, mut rows) = (text_x, 1);
            if let Some(labels) = app.labels.get(&oid) {
                let shows = |label: &Label| app.shows(label);
                let (last_x, last_y) = draw_labels(buf, x, y, text_end, labels, color, app.plain, shows, wrapping.then_some(&below));
                (x, rows) = (last_x, last_y - y + 1);
            }
            // Un repli dit combien de commits il range, dans la teinte de sa
            // branche ; un clic sur la pastille le défait.
            if let Some(fold) = fold {
                let (at, style) = (y + rows - 1, Style::new().fg(color).bg(CHIP_BG).add_modifier(Modifier::BOLD));
                let chip_end = put(buf, x, at, text_end, &format!(" +{} ", thousands(fold.count)), style);
                if chip_end > x {
                    app.hit.fold_marks.push((Rect::new(x, at, chip_end - x, 1), row));
                    x = chip_end + 1;
                }
            }
            if !wrapping {
                put(buf, x, y, text_end, &meta.subject, bright);
                break 'line (1, true);
            }
            // Le message se poursuit sous lui-même ; les branches du graphe le longent.
            let (first, mut rest) = split_words(&meta.subject, text_end.saturating_sub(x));
            put(buf, x, y + rows - 1, text_end, first, bright);
            while !rest.is_empty() && y + rows < bottom {
                let next = y + rows;
                below.draw(buf, next);
                let (part, more) = split_words(rest, text_end - text_x);
                put(buf, text_x, next, text_end, part, bright);
                rest = more;
                rows += 1;
            }
            (rows, rest.is_empty())
        };
        app.hit.graph_rows.extend(std::iter::repeat_n(row, rows as usize));
        if complete {
            whole += 1;
            selected_shown |= selected;
        }
        y += rows;
        if let Some(fold) = fold {
            folded.push((fold.last, fold.col));
        }
    }
    (whole, selected_shown)
}

/// De quoi poursuivre une ligne du graphe sur la rangée du dessous : son fond,
/// les branches qui la longent, et jusqu'où l'on peut descendre.
struct Below<'a> {
    area: Rect,
    end: u16,
    bottom: u16,
    row_bg: Option<Color>,
    cells: &'a [Cell],
    lane_bg: Color,
    /// Cellules des branches repliées qui longent la ligne.
    dotted: &'a [usize],
}

impl Below<'_> {
    /// Une rangée de plus pour la même ligne : son fond et les branches qui la longent.
    fn draw(&self, buf: &mut Buffer, y: u16) {
        if let Some(bg) = self.row_bg {
            buf.set_style(Rect::new(self.area.x, y, self.area.width, 1), Style::new().bg(bg));
        }
        draw_graph_below(buf, self.area.x + GUTTER, y, self.end, self.cells, self.lane_bg, self.dotted);
    }

    /// Il reste de la place sous la rangée `y`.
    fn room(&self, y: u16) -> bool {
        y + 1 < self.bottom
    }
}

/// Sous la première rangée d'une ligne repliée : les branches qui descendent
/// vers la ligne suivante se prolongent d'un trait.
fn draw_graph_below(buf: &mut Buffer, x0: u16, y: u16, end: u16, cells: &[Cell], lane_bg: Color, dotted: &[usize]) {
    for (i, cell) in cells.iter().enumerate().filter(|(_, cell)| cell.bits & DOWN != 0) {
        let style = Style::new().fg(palette(cell.color)).bg(lane_bg);
        put(buf, x0 + i as u16, y, end, if dotted.contains(&i) { FOLD_LANE } else { "│" }, style);
    }
}

fn copy_icon(plain: bool) -> &'static str {
    if plain { COPY_PLAIN } else { COPY }
}

/// Étiquettes d'un commit avec leur texte, dans l'ordre d'affichage. Une branche
/// distante posée sur le même commit que la branche locale du même nom la suit,
/// réduite à « &origin » : son nom n'apprendrait rien de plus. Le booléen la
/// signale : elle s'accole alors au cartouche de sa branche locale. `shows`
/// écarte les branches que le graphe ne montre pas.
fn label_texts(labels: &[Label], shows: impl Fn(&Label) -> bool) -> Vec<(String, &Label, bool)> {
    let labels: Vec<&Label> = labels.iter().filter(|label| shows(label)).collect();
    // Le dépôt distant, si `remote` est la branche `local` chez lui.
    let twin = |local: &Label, remote: &Label| -> Option<String> {
        let (origin, branch) = remote.name.split_once('/')?;
        (remote.kind == RefKind::Remote && local.kind == RefKind::Local && branch == local.name)
            .then(|| format!("&{origin}"))
    };
    let mut out: Vec<(String, &Label, bool)> = Vec::new();
    for &label in &labels {
        match label.kind {
            RefKind::Local => {
                out.push((label.name.clone(), label, false));
                out.extend(labels.iter().filter_map(|&remote| Some((twin(label, remote)?, remote, true))));
            }
            RefKind::Remote => {
                if !labels.iter().any(|&local| twin(local, label).is_some()) {
                    out.push((label.name.clone(), label, false));
                }
            }
            RefKind::Tag => out.push((label.name.clone(), label, false)),
        }
    }
    out
}

/// Étiquettes en flèche pointant vers le commit, à gauche. Une branche distante
/// réduite à « &origin » prolonge le cartouche de sa branche locale : un simple
/// rectangle, sans flèche ni espace entre les deux. La branche courante
/// s'annonce comme dans `git log` : « HEAD → nom ». Un tag ne pointe rien : son
/// cartouche est un simple rectangle, derrière son icône.
///
/// Les cartouches qui ne tiennent pas sur la rangée sont comptés dans un « +N »,
/// à moins que les lignes ne soient repliées (`below`) : ils passent alors à la
/// rangée suivante, pour qu'on les voie tous. Renvoie la colonne et la rangée où
/// s'arrête le dernier.
#[allow(clippy::too_many_arguments)]
fn draw_labels(
    buf: &mut Buffer,
    mut x: u16,
    mut y: u16,
    end: u16,
    labels: &[Label],
    color: Color,
    plain: bool,
    shows: impl Fn(&Label) -> bool,
    below: Option<&Below>,
) -> (u16, u16) {
    let arrow = if plain { ARROW_PLAIN } else { ARROW };
    let labels = label_texts(labels, shows);
    // Nom affiché de chaque cartouche, et sa largeur sans l'espace qui le suit.
    let shown: Vec<(String, &Label, bool, u16)> = labels
        .iter()
        .map(|(name, label, joined)| {
            let name: String = if name.chars().count() > 32 {
                name.chars().take(31).chain(['…']).collect()
            } else {
                name.clone()
            };
            // HEAD détaché porte déjà ce nom : git n'admet pas de branche « HEAD ».
            let name = if label.is_head && name != "HEAD" { format!("HEAD → {name}") } else { name };
            // Flèche (sauf accolée) et marges du nom ; un tag porte son icône et
            // l'espace qui l'en sépare, mais aucune flèche.
            let chrome = match (*joined, label.kind == RefKind::Tag) {
                (true, _) => 2,
                (false, false) => 3,
                (false, true) => 4,
            };
            let room = width(&name) + chrome;
            (name, *label, *joined, room)
        })
        .collect();
    let start = x;
    let mut i = 0;
    while let Some((name, label, joined, _)) = shown.get(i) {
        // Un cartouche et la jumelle qui s'y accole ne se séparent pas.
        let group = 1 + shown[i + 1..].iter().take_while(|next| next.2).count();
        let needed: u16 = shown[i..i + group].iter().map(|part| part.3).sum::<u16>() + 1;
        let remaining = shown.len() - i;
        let wraps = below.is_some_and(|below| below.room(y));
        // Place gardée pour le compteur « +N » des étiquettes non affichées.
        let reserve = if remaining > 1 && !wraps { 4 } else { 0 };
        if x + needed + reserve > end {
            // Une rangée de plus ; sur une rangée vierge, le cartouche passe quand même.
            if let (true, Some(context)) = (wraps && x > start, below) {
                y += 1;
                context.draw(buf, y);
                x = start;
                continue;
            }
            if !wraps {
                x = put(buf, x, y, end, &format!("+{remaining}"), Style::new().fg(DIM)) + 1;
                break;
            }
        }
        let tag = label.kind == RefKind::Tag;
        let (bg, fg) = match label.kind {
            RefKind::Local => (color, Color::Black),
            RefKind::Remote => (REMOTE_BG, color),
            RefKind::Tag => (TAG_BG, Color::Gray),
        };
        let mut style = Style::new().fg(fg).bg(bg);
        if label.is_head {
            style = style.add_modifier(Modifier::BOLD);
        }
        if tag {
            let icon = if plain { TAG_ICON_PLAIN } else { TAG_ICON };
            x = put(buf, x, y, end, &format!(" {icon}"), style.fg(TAG_COLOR));
        } else if !joined {
            x = put(buf, x, y, end, arrow, Style::new().fg(bg));
        }
        x = put(buf, x, y, end, &format!(" {name} "), style);
        // Pas d'espace avant une étiquette accolée.
        if !shown.get(i + 1).is_some_and(|next| next.2) {
            x += 1;
        }
        i += 1;
    }
    (x, y)
}

fn draw_pane_header(buf: &mut Buffer, app: &mut App, area: Rect) {
    let depth = app.depth();
    let end = area.right() - 1;

    // Index de profondeur : seuls les niveaux atteints, le courant surligné. Ils
    // se comptent à partir du premier niveau de l'outil.
    let shift = app.level_shift();
    let depth = depth.saturating_sub(shift).max(1);
    let chips_w = u16::from(depth) * 4 - 1;
    let chips_x = end.saturating_sub(chips_w).max(area.x);
    for level in 1..=depth {
        let x = chips_x + u16::from(level - 1) * 4;
        let style = if level == depth {
            Style::new().fg(Color::Black).bg(Color::LightBlue).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(Color::Gray).bg(CHIP_BG)
        };
        put(buf, x, area.y, end, &format!(" {level} "), style);
        app.hit.chips.push((Rect::new(x, area.y, 3, 1), level));
    }

    let Some(pane) = &app.pane else { return };
    let title_end = chips_x.saturating_sub(2);
    let bold = Style::new().add_modifier(Modifier::BOLD);
    match (&pane.diff, &pane.files) {
        (Some(diff), FilesState::Ready(files)) => {
            let path = files.get(diff.file).map_or("", |f| f.path.as_str());
            let room = title_end.saturating_sub(area.x + 1);
            put(buf, area.x + 1, area.y, title_end, &tail(path, room), bold);
        }
        // Dans `gitchange`, l'encadré de la liste porte déjà ce titre.
        _ if pane.oid.is_worktree() => {
            if app.tool == Tool::Log {
                put(buf, area.x + 1, area.y, title_end, "Uncommitted changes", bold);
            }
        }
        _ => {
            let x = put(buf, area.x + 1, area.y, title_end, &format!("Commit {}", pane.oid.short()), bold);
            if x + 2 < title_end {
                put(buf, x + 1, area.y, title_end, copy_icon(app.plain), Style::new());
                app.hit.pane_copy = Some(Rect::new(x, area.y, 3, 1));
            }
        }
    }
}

/// Niveau 2 : le commit et ses fichiers modifiés.
fn draw_files(buf: &mut Buffer, app: &mut App, area: Rect) {
    let plain_minus = "−";
    let dim = Style::new().fg(DIM);
    let green = Style::new().fg(Color::Green);
    let red = Style::new().fg(Color::Red);
    let x0 = area.x + 1;
    let end = area.right() - 1;
    let list_y = area.y + 3;
    let list_h = area.height.saturating_sub(3);
    app.pane_height = list_h as usize;
    let plain = app.plain;
    let (merging, against) = (app.tool == Tool::Changes && app.merging.is_some(), app.against);
    let Some(pane) = &mut app.pane else { return };

    // Encadré : le libellé du commit et son auteur sur un fond légèrement tramé.
    buf.set_style(Rect::new(area.x, area.y, area.width, area.height.min(2)), Style::new().bg(CARD_BG));
    // L'icône qui copie le message entier tient le bout de la ligne : un libellé
    // est souvent plus long que la place, et une icône qui le suit disparaîtrait
    // justement là où le message vaut la peine d'être copié.
    let icon = (!pane.oid.is_worktree() && end > x0 + 8).then_some(Rect::new(end - 3, area.y, 3, 1));
    let room = icon.map_or(end, |icon| icon.x.saturating_sub(1));
    put(buf, x0, area.y, room, &pane.meta.subject, Style::new().add_modifier(Modifier::BOLD));
    if let Some(icon) = icon {
        put(buf, icon.x, area.y, end, copy_icon(plain), Style::new().bg(CARD_BG));
    }
    let info = if pane.oid.is_worktree() {
        match (merging, against) {
            (true, Against::Merge) => "what you resolved, compared to what git merged on its own · m: all changes since HEAD".to_string(),
            (true, Against::Head) => "working tree and index, compared to HEAD · m: only what you resolved".to_string(),
            (false, _) => "working tree and index, compared to HEAD".to_string(),
        }
    } else {
        format!("{} · {}", pane.meta.author, relative(now_secs(), pane.meta.time, true))
    };
    put(buf, x0, area.y + 1, end, &info, Style::new().fg(Color::Gray));

    app.hit.card_copy = icon;
    let Some(pane) = &mut app.pane else { return };
    let files: &[FileEntry] = match &pane.files {
        FilesState::Loading => {
            put(buf, x0, area.y + 2, end, "Loading files…", dim);
            return;
        }
        FilesState::Failed(err) => {
            put(buf, x0, area.y + 2, end, err, red);
            return;
        }
        FilesState::Ready(files) => files,
    };
    if files.is_empty() && pane.oid.is_worktree() {
        let nothing = match (merging, against) {
            (true, Against::Merge) => "Nothing resolved yet: the files are as git merged them.",
            _ => "No changes: the working tree matches HEAD.",
        };
        put(buf, x0, area.y + 2, end, nothing, dim);
        return;
    }
    let added: u32 = files.iter().filter_map(|f| f.added).sum();
    let deleted: u32 = files.iter().filter_map(|f| f.deleted).sum();
    let plural = if files.len() > 1 { "s" } else { "" };
    // Une recherche a pu écarter des fichiers : le décompte le dit.
    let summary = match pane.hidden_files {
        0 => format!("{} file{plural} changed", files.len()),
        hidden => format!("{} of {} files match the search", files.len(), files.len() + hidden),
    };
    put(buf, x0, area.y + 2, end, &summary, dim);
    put_right(buf, x0, area.y + 2, end, &format!("{plain_minus}{deleted}"), red);
    put_right(buf, x0, area.y + 2, end.saturating_sub(8), &format!("+{added}"), green);

    if list_h == 0 {
        return;
    }
    // La sélection reste dans la fenêtre de la liste.
    pane.file_sel = pane.file_sel.min(files.len().saturating_sub(1));
    if pane.file_sel < pane.file_top {
        pane.file_top = pane.file_sel;
    } else if pane.file_sel >= pane.file_top + list_h as usize {
        pane.file_top = pane.file_sel + 1 - list_h as usize;
    }
    app.hit.files = Rect::new(area.x, list_y, area.width, list_h);
    app.hit.file_top = pane.file_top;

    for (i, file) in files.iter().enumerate().skip(pane.file_top).take(list_h as usize) {
        let y = list_y + (i - pane.file_top) as u16;
        if i == pane.file_sel {
            buf.set_style(Rect::new(area.x, y, area.width, 1), Style::new().bg(SEL_BG));
            put(buf, area.x, y, end, "▌", Style::new().fg(ACCENT));
        }
        let status_color = match file.status {
            'A' => Color::Green,
            'D' => Color::Red,
            'R' | 'C' => Color::Cyan,
            _ => Color::Yellow,
        };
        let status = Style::new().fg(status_color).add_modifier(Modifier::BOLD);
        let mut status_text = [0u8; 4];
        put(buf, x0, y, end, file.status.encode_utf8(&mut status_text), status);

        let stats_x = match (file.added, file.deleted) {
            (Some(a), Some(d)) => {
                put_right(buf, x0, y, end, &format!("{plain_minus}{d}"), red);
                put_right(buf, x0, y, end.saturating_sub(8), &format!("+{a}"), green)
            }
            _ => put_right(buf, x0, y, end, "binary", dim),
        };
        let path_end = stats_x.saturating_sub(2);
        let room = path_end.saturating_sub(x0 + 2);
        // Les dossiers s'effacent derrière le nom du fichier.
        let shown = tail(&file.path, room);
        let name_at = shown.rfind('/').map_or(0, |slash| slash + 1);
        let selected = i == pane.file_sel;
        let folders = if selected { Style::new().fg(Color::Gray) } else { dim };
        let name = if selected { Style::new().fg(Color::White) } else { Style::new() };
        let x = put(buf, x0 + 2, y, path_end, &shown[..name_at], folders);
        put(buf, x, y, path_end, &shown[name_at..], name);
    }
}

/// Niveau 3 : diff unifié du fichier, avec numéros de ligne.
fn draw_diff(buf: &mut Buffer, app: &mut App, area: Rect) {
    app.pane_height = area.height as usize;
    let syntax = app.syntax;
    let diff = app.pane.as_mut().and_then(|p| p.diff.as_mut());
    let wrap = app.wrap;
    app.hit.code = diff.and_then(|diff| draw_diff_view(buf, diff, area, (syntax, wrap)));
    shown_rows(app);
}

/// Niveau 4 : le fichier entier dans une fenêtre flottante, modifications en place.
fn draw_full(buf: &mut Buffer, app: &mut App, area: Rect) {
    let panel = Rect::new(area.x + 2, area.y + 1, area.width.saturating_sub(4), area.height.saturating_sub(2));
    if panel.width < 12 || panel.height < 3 {
        return;
    }
    let inner = Rect::new(panel.x + 1, panel.y + 1, panel.width - 2, panel.height - 2);
    app.pane_height = inner.height as usize;
    let (syntax, wrap) = (app.syntax, app.wrap);
    let Some(pane) = &mut app.pane else { return };
    let Some(full) = &mut pane.full else { return };
    let path = match &pane.files {
        FilesState::Ready(files) => files.get(full.file).map_or("", |f| f.path.as_str()),
        _ => "",
    };
    // Position parmi les modifications : celles déjà atteintes ou dépassées.
    let total = full.change_tops().count();
    let reached = full.change_tops().take_while(|&top| top <= full.top).count();
    let count = match (reached, total) {
        (_, 0) if !full.done => "loading…".to_string(),
        (_, 0) => "no change".to_string(),
        (0, 1) => "1 change".to_string(),
        (0, n) => format!("{n} changes"),
        (i, n) => format!("change {i}/{n}"),
    };
    let room = panel.width.saturating_sub(width(&count) + 9);
    let title = format!(" {} · {count} ", tail(path, room));
    // Pendant une recherche dans le code, ces touches lui reviennent.
    let keys = if full.find.is_some() { " n N matches · Esc to clear the search " } else { " n N changes · Tab files · Esc to close " };
    draw_panel(buf, panel, &title, keys);
    // L'intérieur reprend le fond du terminal : les couleurs du diff y restent celles du volet.
    for y in inner.top()..inner.bottom() {
        for x in inner.left()..inner.right() {
            buf[(x, y)].reset();
        }
    }
    // La fenêtre recouvre le diff : c'est dans son code que la souris sélectionne.
    app.hit.code = draw_diff_view(buf, full, inner, (syntax, wrap));
    shown_rows(app);
}

/// Replié, un diff montre moins de lignes que l'écran n'a de rangées : c'est ce
/// nombre de lignes que suivent le défilement par page et la recherche.
fn shown_rows(app: &mut App) {
    if let Some(code) = app.hit.code.as_ref().filter(|code| code.wrap) {
        let rows = code.lines.last().map_or(0, |last| last.0 + 1).saturating_sub(code.lines.first().map_or(0, |first| first.0));
        app.pane_height = rows.max(1);
    }
}

/// Lignes d'un diff à partir de sa position de défilement : en deux colonnes quand
/// les deux versions du fichier existent, en une seule sinon. Renvoie la place
/// du code à l'écran, `None` tant qu'il n'y a rien à lire.
fn draw_diff_view(buf: &mut Buffer, diff: &mut DiffView, area: Rect, (syntax, wrap): (bool, bool)) -> Option<CodeHit> {
    let dim = Style::new().fg(DIM);
    let tones = if syntax { SYNTAX_TONES } else { TONES };
    let x0 = area.x + 1;
    let end = area.right() - 1;
    if diff.lines.is_empty() {
        let text = if diff.done { "No differences to show." } else { "Loading diff…" };
        put(buf, x0, area.y, end, text, dim);
        return None;
    }
    if let Some(sides) = &diff.sides {
        diff.top = diff.top.min(sides.rows.len().saturating_sub(1));
        return Some(draw_sides(buf, area, diff, &sides.rows[diff.top..], (tones, wrap)));
    }
    diff.top = diff.top.min(diff.lines.len() - 1);
    let visible: &[DiffLine] = &diff.lines[diff.top..(diff.top + area.height as usize).min(diff.lines.len())];
    let max_no = visible.iter().map(|l| l.old.max(l.new)).max().unwrap_or(0);
    let num_w = max_no.to_string().len().max(3);
    let number = |n: u32| if n == 0 { " ".repeat(num_w) } else { format!("{n:>num_w$}") };
    // Un fichier ajouté n'a que des lignes vertes : le « + » n'y apprendrait rien.
    let signs = visible.iter().any(|line| matches!(line.kind, LineKind::Del));
    // Numéros, signe éventuel, puis le code.
    let code_x = x0 + 2 * num_w as u16 + 2 + if signs { 2 } else { 0 };
    let room = end.saturating_sub(code_x) as usize;
    // Trop étroit, le code ne se replie pas.
    let wrap = wrap && room >= MIN_WRAP;

    let (mut y, bottom) = (area.y, area.bottom());
    let mut shown: Vec<(usize, usize)> = Vec::new();
    for (i, line) in diff.lines[diff.top..].iter().enumerate() {
        if y >= bottom {
            break;
        }
        let row = diff.top + i;
        let title = match line.kind {
            LineKind::Hunk => Some(Style::new().fg(Color::Cyan)),
            LineKind::Meta => Some(dim.add_modifier(Modifier::ITALIC)),
            _ => None,
        };
        if let Some(style) = title {
            put(buf, x0, y, end, &line.text, style);
            shown.push((row, 0));
            y += 1;
            continue;
        }
        let (bg, sign, sign_color) = match line.kind {
            LineKind::Add => (Some(tones.add), "+", Color::LightGreen),
            LineKind::Del => (Some(tones.del), "−", Color::LightRed),
            _ => (None, " ", DIM),
        };
        // Replié, le code ne défile plus de côté : chaque rangée reprend où finit la précédente.
        for part in 0..parts(line, room, wrap) {
            if y >= bottom {
                break;
            }
            if let Some(bg) = bg {
                buf.set_style(Rect::new(area.x, y, area.width, 1), Style::new().bg(bg));
            }
            if part == 0 {
                let numbers = format!("{} {}", number(line.old), number(line.new));
                // Les numéros de ligne sont estompés : ils s'effacent derrière le contenu.
                let x = put(buf, x0, y, end, &numbers, dim);
                if signs {
                    put(buf, x + 1, y, end, sign, Style::new().fg(sign_color).add_modifier(Modifier::BOLD));
                }
            }
            let skip = if wrap { part * room } else { diff.x };
            put_code(buf, code_x, y, end, line, skip, (&[], Color::Reset));
            mark_finds(buf, (code_x, y, end), skip, diff.find.as_ref(), (row, Side::Left));
            if let Some(columns) = diff.select.and_then(|select| select.columns(Side::Left, row)) {
                mark_selection(buf, (code_x, y, end), skip, line, columns);
            }
            shown.push((row, part));
            y += 1;
        }
    }
    let lower_edge = lower_edge(buf, area);
    Some(CodeHit { area, lines: shown, wrap, skip: diff.x, left: code_x, right: None, lower_edge })
}

/// Nombre de rangées qu'occupe une ligne de code dans `room` cellules.
fn parts(line: &DiffLine, room: usize, wrap: bool) -> usize {
    if wrap { line.text.chars().count().div_ceil(room).max(1) } else { 1 }
}

/// Ligne de l'écran où une sélection commence à faire défiler le diff vers le
/// bas : celle qui suit le diff, ou sa dernière s'il touche le bas de l'écran.
fn lower_edge(buf: &Buffer, area: Rect) -> u16 {
    if area.bottom() >= buf.area.bottom() { area.bottom().saturating_sub(1) } else { area.bottom() }
}

/// Fond de la sélection à la souris sur une ligne de code.
fn mark_selection(buf: &mut Buffer, at: (u16, u16, u16), skip: usize, line: &DiffLine, (from, to): (usize, usize)) {
    let len = line.text.chars().count();
    // Une ligne prise jusqu'au bout déborde d'une cellule : son saut de ligne.
    let to = if to == usize::MAX { len + 1 } else { to.min(len) };
    mark_span(buf, at, skip, (from, to), Style::new().bg(SELECT_BG));
}

/// Occurrences de la recherche sur une ligne de la vue, d'un côté : en noir sur
/// fond vif, l'occurrence courante d'une autre teinte.
fn mark_finds(buf: &mut Buffer, at: (u16, u16, u16), skip: usize, find: Option<&Find>, (row, side): (usize, Side)) {
    let Some(find) = find else { return };
    for (start, len, current) in find.on(row, side) {
        let bg = if current { FIND_CURRENT_BG } else { FIND_BG };
        mark_span(buf, at, skip, (start, start + len), Style::new().fg(Color::Black).bg(bg));
    }
}

/// Écrit le texte d'une ligne de diff à partir du caractère `skip` ; `marks`
/// désigne ses passages modifiés et leur fond.
fn put_code(buf: &mut Buffer, x: u16, y: u16, end: u16, line: &DiffLine, skip: usize, marks: (&[Range<usize>], Color)) {
    put_tinted(buf, (x, y, end), &line.text, &line.tints, skip, marks);
}

/// Dessine les cellules du graphe d'une ligne selon le style des commits ;
/// `node` est la puce du commit. Chaque colonne active reçoit un fond `lane_bg`,
/// large d'une cellule. `tint` remplace la teinte des branches sur toute la
/// ligne. `dotted` : cellules des branches repliées qui longent la ligne.
#[allow(clippy::too_many_arguments)]
fn draw_graph_row(
    buf: &mut Buffer,
    x0: u16,
    y: u16,
    end: u16,
    cells: &[Cell],
    width: usize,
    (nodes, node): (NodeStyle, &str),
    (lane_bg, tint): (Color, Option<Color>),
    dotted: &[usize],
) {
    let at = |i: usize| cells.get(i).copied().unwrap_or_default();
    for i in 0..width {
        let cell = at(i);
        let before = if i > 0 { at(i - 1) } else { Cell::default() };
        let is_commit = cell.bits & COMMIT != 0;
        let after_commit = before.bits & COMMIT != 0;
        let lane = cell.bits & (UP | DOWN | COMMIT) != 0;
        let mut glyph = [0u8; 4];
        let (text, color, bold): (&str, u8, bool) = match nodes {
            NodeStyle::Rail if is_commit => {
                // La ligne traverse la cellule et tend un bras vers la puce.
                let mut bits = cell.bits & (UP | DOWN) | RIGHT;
                if before.bits & RIGHT != 0 {
                    bits |= LEFT;
                }
                let rail = Cell { bits, color: cell.color };
                (rail.glyph().encode_utf8(&mut glyph), cell.color, false)
            }
            NodeStyle::Rail if after_commit => (node, before.color, true),
            _ if cell.bits == 0 => continue,
            _ if is_commit => (node, cell.color, true),
            // Une branche repliée ne fait que passer : son trait le dit.
            _ if cell.bits == UP | DOWN && dotted.contains(&i) => (FOLD_LANE, cell.color, false),
            _ => (cell.glyph().encode_utf8(&mut glyph), cell.color, false),
        };
        let mut style = Style::new().fg(tint.unwrap_or(palette(color)));
        if bold {
            style = style.add_modifier(Modifier::BOLD);
        }
        if lane {
            style = style.bg(lane_bg);
        }
        put(buf, x0 + i as u16, y, end, text, style);
    }
}

/// Diff en deux colonnes : l'ancienne version à gauche, la nouvelle à droite.
fn draw_sides(buf: &mut Buffer, area: Rect, diff: &DiffView, rows: &[(u32, u32)], (tones, wrap): (Tones, bool)) -> CodeHit {
    let lines = diff.lines.as_slice();
    let dim = Style::new().fg(DIM);
    let x0 = area.x + 1;
    let end = area.right() - 1;
    let mid = x0 + (end - x0) / 2;
    let window = &rows[..rows.len().min(area.height as usize)];
    let line = |index: u32| (index != NO_LINE).then(|| &lines[index as usize]);
    let max_no = window
        .iter()
        .map(|&(l, r)| line(l).map_or(0, |d| d.old).max(line(r).map_or(0, |d| d.new)))
        .max()
        .unwrap_or(0);
    let num_w = max_no.to_string().len().max(3);
    // De chaque côté : le numéro de ligne, une espace, puis le code.
    let code = num_w as u16 + 1;
    let (left_x, right_x) = (x0 + code, mid + 2 + code);
    let (left_room, right_room) = (mid.saturating_sub(left_x) as usize, end.saturating_sub(right_x) as usize);
    // Trop étroit, le code ne se replie pas.
    let wrap = wrap && left_room.min(right_room) >= MIN_WRAP;

    // `changed` : fond d'une ligne modifiée, puis ses passages modifiés et leur fond.
    type Changed<'a> = Option<(Color, &'a [Range<usize>], Color)>;
    // Une rangée d'un côté. `at` : ligne de la vue et côté, pour y poser la recherche
    // et la sélection ; `part` : rang de la rangée dans une ligne repliée.
    let side = |buf: &mut Buffer, (x, y, end): (u16, u16, u16), content: Option<(&DiffLine, u32)>, changed: Changed, at: (usize, Side), part: usize| {
        let bg_area = match at.1 {
            Side::Left => Rect::new(area.x, y, mid - area.x, 1),
            Side::Right => Rect::new(mid + 1, y, area.right() - mid - 1, 1),
        };
        let Some((line, number)) = content else {
            buf.set_style(bg_area, Style::new().bg(VOID_BG));
            return;
        };
        let (bg, marks, mark_bg) = changed.unwrap_or((Color::Reset, &[], Color::Reset));
        if changed.is_some() {
            buf.set_style(bg_area, Style::new().bg(bg));
        }
        let room = end.saturating_sub(x) as usize;
        // Replié, le code ne défile plus de côté : chaque rangée reprend où finit la précédente.
        let skip = if wrap { part * room } else { diff.x };
        if part == 0 {
            put(buf, x - code, y, end, &format!("{number:>num_w$}"), dim);
        } else if part >= parts(line, room, wrap) {
            // L'autre côté est plus long : il ne reste ici que le fond.
            return;
        }
        put_code(buf, x, y, end, line, skip, (marks, mark_bg));
        mark_finds(buf, (x, y, end), skip, diff.find.as_ref(), at);
        if let Some(columns) = diff.select.and_then(|select| select.columns(at.1, at.0)) {
            mark_selection(buf, (x, y, end), skip, line, columns);
        }
    };

    let (mut y, bottom) = (area.y, area.bottom());
    let mut shown: Vec<(usize, usize)> = Vec::new();
    for (i, &(l, r)) in rows.iter().enumerate() {
        if y >= bottom {
            break;
        }
        let row = diff.top + i;
        let (left, right) = (line(l), line(r));
        if l == r
            && let Some(same) = left
        {
            let title = match same.kind {
                LineKind::Hunk => Some(Style::new().fg(Color::Cyan)),
                LineKind::Meta => Some(dim.add_modifier(Modifier::ITALIC)),
                _ => None,
            };
            if let Some(style) = title {
                put(buf, x0, y, end, &same.text, style);
                shown.push((row, 0));
                y += 1;
                continue;
            }
        }
        let changed = l != r;
        // Une ligne retirée face à celle qui la remplace : ce qui change entre les deux ressort.
        let (old_marks, new_marks) = match (left, right) {
            (Some(old), Some(new)) if changed => inline_changes(&old.text, &new.text),
            _ => Default::default(),
        };
        let removed = changed.then_some((tones.del, old_marks.as_slice(), tones.del_mark));
        let added = changed.then_some((tones.add, new_marks.as_slice(), tones.add_mark));
        // La ligne prend la hauteur du côté le plus long.
        let height = left.map_or(1, |d| parts(d, left_room, wrap)).max(right.map_or(1, |d| parts(d, right_room, wrap)));
        for part in 0..height {
            if y >= bottom {
                break;
            }
            side(buf, (left_x, y, mid), left.map(|d| (d, d.old)), removed, (row, Side::Left), part);
            side(buf, (right_x, y, end), right.map(|d| (d, d.new)), added, (row, Side::Right), part);
            put(buf, mid, y, end, "│", dim);
            shown.push((row, part));
            y += 1;
        }
    }
    let (right, lower_edge) = (Some((mid, right_x)), lower_edge(buf, area));
    CodeHit { area, lines: shown, wrap, skip: diff.x, left: left_x, right, lower_edge }
}

/// Hiérarchie des branches : une ligne par branche, sans les commits.
fn draw_hierarchy(buf: &mut Buffer, app: &mut App, header: Rect, body: Rect) {
    let dim = Style::new().fg(DIM);
    let end = body.right() - 1;
    let plain = app.plain;
    app.pane_height = body.height as usize;

    let x = draw_title(buf, app, header.x + 1, header.y, end);
    put(buf, x, header.y, end, " · branch hierarchy", dim);

    let Some(view) = &mut app.hierarchy else { return };
    let (rows, hidden) = match &view.state {
        HierState::Loading => {
            put(buf, body.x + 1, body.y, end, "Computing the hierarchy…", dim);
            return;
        }
        HierState::Failed(err) => {
            put(buf, body.x + 1, body.y, end, err, Style::new().fg(Color::Red));
            return;
        }
        HierState::Ready { rows, hidden } => (rows, *hidden),
    };
    let mut count = format!("{} branches", rows.len());
    if hidden > 0 {
        count.push_str(&format!(" · {hidden} older ones hidden"));
    }
    put_right(buf, header.x + 10, header.y, end, &count, dim);
    if rows.is_empty() {
        put(buf, body.x + 1, body.y, end, "No local branches.", dim);
        return;
    }

    let height = body.height as usize;
    view.sel = view.sel.min(rows.len() - 1);
    if view.sel < view.top {
        view.top = view.sel;
    } else if view.sel >= view.top + height {
        view.top = view.sel + 1 - height;
    }
    app.hit.branches = body;
    app.hit.branch_top = view.top;

    for (i, row) in rows.iter().enumerate().skip(view.top).take(height) {
        let y = body.y + (i - view.top) as u16;
        if i == view.sel {
            buf.set_style(Rect::new(body.x, y, body.width, 1), Style::new().bg(SEL_BG));
        }
        // La couleur dit l'état par rapport au parent, comme dans git machete.
        let color = match row.sync {
            Sync::Root => Color::LightBlue,
            Sync::UpToDate => Color::Green,
            Sync::Stale => Color::LightRed,
            Sync::Merged => Color::Gray,
        };
        let mut x = body.x + 2;
        for guide in &row.guides {
            x = put(buf, x, y, end, if *guide { "│  " } else { "   " }, dim);
        }
        if row.depth > 0 {
            x = put(buf, x, y, end, if row.last { "╰─ " } else { "├─ " }, Style::new().fg(color));
        }

        let (bg, fg) = if row.sync == Sync::Merged { (REMOTE_BG, Color::Gray) } else { (color, Color::Black) };
        let mut label = Style::new().fg(fg).bg(bg);
        if row.branch.is_head {
            label = label.add_modifier(Modifier::BOLD);
        }
        x = put(buf, x, y, end, if plain { ARROW_PLAIN } else { ARROW }, Style::new().fg(bg));
        x = put(buf, x, y, end, &format!(" {} ", row.branch.name), label);
        if row.branch.is_head {
            x = put(buf, x + 1, y, end, "← HEAD", Style::new().add_modifier(Modifier::BOLD));
        }

        let state = match (row.sync, row.ahead, row.behind) {
            (Sync::Root, ..) => String::new(),
            (Sync::Merged, ..) => "merged".to_string(),
            (Sync::UpToDate, 0, _) => "same commit".to_string(),
            (Sync::UpToDate, ahead, _) => format!("↑{ahead}"),
            (Sync::Stale, ahead, behind) => format!("↑{ahead} ↓{behind} · needs rebase"),
        };
        if !state.is_empty() {
            x = put(buf, x + 1, y, end, &state, Style::new().fg(color)) + 1;
        }
        let remote = match row.branch.remote {
            Remote::InSync => "",
            Remote::Untracked => "(no upstream)",
            Remote::Ahead => "(to push)",
            Remote::Behind => "(behind remote)",
            Remote::Diverged => "(diverged from remote)",
            Remote::Gone => "(remote gone)",
        };
        put(buf, x + 1, y, end, remote, dim);
    }
}

/// Raccourcis du panneau flottant : (touches, effet). Sans touche, c'est un titre de section.
const SHORTCUTS: &[(&str, &str)] = &[
    ("", "Navigation"),
    ("↑ ↓  j k", "Move the selection, scroll a diff"),
    ("PgUp PgDn · g G", "Move by one page · jump to the first / last item"),
    ("H", "Jump to the HEAD commit in the graph, without opening it"),
    ("Enter", "Open the commit, the file diff, then the whole file"),
    ("n N", "Next / previous change in a diff or in the whole file"),
    ("Tab", "Next commit or file, one level up; Shift+Tab: previous"),
    ("/", "Search a diff: then n N for the matches, Ctrl+V pastes"),
    ("← →  h l", "Scroll a diff sideways"),
    ("1 2 3 4", "Go to a level: graph, files, diff, whole file"),
    ("q  Esc", "Go back one level, leave a search; q quits from the graph"),
    ("", ""),
    ("", "Actions"),
    ("y", "Copy: yy the line, ym message, yt tag, yb branch, yc hash"),
    ("V", "Select commits along a branch, or lines of a diff: j k, y"),
    ("c · C", "Collapse or expand the branch, or the selection · expand all"),
    ("L", "History of the file, or of the change on screen"),
    ("e · E", "Inside Neovim: open the file there, this tool hidden · in a tab"),
    ("b h · b f", "Branch hierarchy · pick the branches of the graph"),
    ("b t · r", "Show or hide the tags · in the hierarchy, root here"),
    ("b o · b O", "Hide the remote branches (origin) · show only them"),
    ("b p", "Pin above the graph the branches scrolled out of sight, or not"),

    ("s", "Search: c hash, m message, f file, h +h -h hunk"),
    ("S · z · R", "Commit style · wrap the lines and the labels · refresh"),
    ("? · Ctrl+C", "Show or hide this panel · quit"),
    ("", ""),
    ("", "Mouse"),
    ("Click · wheel", "Select a commit or a file, Enter opens it · scroll"),
    ("Click chevron", "In the margin of the graph: collapse or expand a branch"),
    ("Click pinned branch", "Above the graph: jump to the commit of that branch"),
    ("Click copy icon", "The hash of the open commit, or its whole message"),
    ("Click header", "On the folder: copy its path; on the repo: its URL"),
    ("Drag on a diff", "Select code: it is copied when the button is released"),
];

/// Raccourcis de `gitchange` : ceux de `gitlog` qui ne tiennent pas au graphe.
const CHANGES_SHORTCUTS: &[(&str, &str)] = &[
    ("", "Navigation"),
    ("↑ ↓  j k", "Move the selection, scroll a diff"),
    ("PgUp PgDn · g G", "Move by one page · jump to the first / last item"),
    ("Enter", "Open the file diff, then the whole file"),
    ("n N", "Next / previous change in a diff or in the whole file"),
    ("Tab", "Next file, without leaving the view; Shift+Tab: previous"),
    ("/", "Search a diff: then n N for the matches, Ctrl+V pastes"),
    ("← →  h l", "Scroll a diff sideways"),
    ("1 2 3", "Go to a level: files, diff, whole file"),
    ("q  Esc", "Go back one level, leave a search; q quits from the files"),
    ("", ""),
    ("", "Actions"),
    ("y", "Copy: yy the path, yn the file name, yp the full path"),
    ("V", "Select lines of a diff: j k extend, y copies, Esc drops"),
    ("L", "History of the file, or of the change on screen"),
    ("e · E", "Inside Neovim: open the file there, this tool hidden · in a tab"),
    ("z", "Wrap or cut the long lines"),
    ("R", "Refresh: read the changes again"),
    ("m", "In a merge: what you resolved, or all changes since HEAD"),
    ("?", "Show or hide this panel"),
    ("Ctrl+C", "Quit"),
    ("", ""),
    ("", "Mouse"),
    ("Click", "Select a file: Enter opens its diff"),
    ("Click header", "On the folder: copy its path; on the repo: its URL"),
    ("Wheel", "Scroll the list or the diff"),
    ("Drag on a diff", "Select code: it is copied when the button is released"),
];

/// Types de recherche du sous-menu : (touches, ce qui est examiné).
const SEARCH_KINDS: &[(&str, &str)] = &[
    ("c", "commit hash"),
    ("m", "commit message"),
    ("f", "file name"),
    ("h", "hunk: any changed line"),
    ("+h", "hunk: added lines"),
    ("-h", "hunk: removed lines"),
];

/// Commandes du sous-menu des branches : (touche, effet).
const BRANCH_KEYS: &[(&str, &str)] = &[
    ("h", "hierarchy of the branches"),
    ("f", "pick the branches of the graph"),
    ("o", "show or hide the remote branches"),
    ("O", "remote branches only, or all"),
    ("t", "show or hide the tags"),
    ("p", "pin the branches above the graph, or not"),
];

/// Panneaux des branches, par-dessus le graphe ou la hiérarchie : le sous-menu
/// de `b`, puis la liste des branches à cocher.
fn draw_branch_panels(buf: &mut Buffer, app: &mut App, area: Rect) {
    match &app.prompt {
        Some(Prompt::Branches) => draw_menu(buf, area, " Branches ", BRANCH_KEYS, None),
        // Le sous-menu de `y` vaut dans les mêmes vues, et se pose au même endroit.
        Some(Prompt::Copy) => {
            let rows: Vec<MenuRow> = app.copy_menu().iter().map(|line| MenuRow::new(line.key, line.text.as_str(), line.live)).collect();
            draw_rows(buf, area, " Copy ", " Esc to cancel ", &rows, None);
        }
        // Plusieurs tags ou plusieurs branches : la liste, et le rang qui en prend un d'un coup.
        Some(Prompt::CopyOne { what, names, sel }) => {
            let room = (area.height.saturating_sub(2) as usize).max(1);
            let top = (sel + 1).saturating_sub(room);
            let rank = |index: usize| if index < 9 { (index + 1).to_string() } else { String::new() };
            let rows: Vec<MenuRow> = names.iter().enumerate().skip(top).take(room).map(|(index, name)| MenuRow::new(rank(index), name.as_str(), true)).collect();
            draw_rows(buf, area, &format!(" Copy a {what} "), " Enter copies · Esc ", &rows, Some(sel - top));
        }
        _ => {}
    }
    draw_picker(buf, app, area);
}

/// Liste des branches à cocher pour le graphe, au centre de l'écran. La recherche
/// n'y filtre rien : elle surligne les branches trouvées, la ligne du bas la rappelle.
fn draw_picker(buf: &mut Buffer, app: &mut App, area: Rect) {
    let scope = app.scope;
    let Some(picker) = &mut app.picker else { return };
    let name_w = picker.items.iter().map(|(_, name)| width(name)).max().unwrap_or(0);
    let w = (name_w + 12).clamp(58, 96).min(area.width.saturating_sub(2));
    // Le cadre, la liste, puis une ligne pour les touches ou la recherche.
    let h = (picker.items.len() as u16 + 3).min(area.height.saturating_sub(2));
    if w < 20 || h < 4 {
        return;
    }
    let panel = Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h);
    let checked = picker.checked.iter().filter(|&&checked| checked).count();
    let title = format!(" Branches in the graph · {checked}/{} ", picker.items.len());
    draw_panel(buf, panel, &title, " Enter to apply · Esc to cancel ");

    // Le cadre laisse sa couleur aux cellules : le texte reprend celle du terminal.
    let base = Style::new().bg(PANEL_BG).fg(Color::Reset);
    let (x0, right) = (panel.x + 2, panel.right() - 1);
    let rows = (h - 3) as usize;
    picker.height = rows;
    // Le curseur reste dans la partie visible de la liste.
    picker.top = picker.top.min(picker.sel).max((picker.sel + 1).saturating_sub(rows));
    for (i, index) in (picker.top..picker.items.len()).take(rows).enumerate() {
        let y = panel.y + 1 + i as u16;
        let (kind, name) = &picker.items[index];
        let current = index == picker.sel;
        let row = if current { base.bg(SEL_BG) } else { base };
        buf.set_style(Rect::new(panel.x + 1, y, w - 2, 1), row);
        let (mark, mark_style) = match picker.checked[index] {
            true => ("[x]", row.fg(ACCENT).add_modifier(Modifier::BOLD)),
            false => ("[ ]", row.fg(DIM)),
        };
        let x = put(buf, x0, y, right, mark, mark_style);
        // En retrait : une branche que la nature choisie (`b` `o`, `b` `O`) écarte du graphe.
        let hidden = matches!((scope, kind), (Scope::Local, RefKind::Remote) | (Scope::Remote, RefKind::Local));
        let name_style = if hidden || !picker.checked[index] { row.fg(DIM) } else { row };
        put(buf, x + 1, y, right, name, name_style);
        if picker.matches(index) {
            let exact = picker.query.chars().any(char::is_uppercase);
            let folded = if exact { name.clone() } else { name.to_lowercase() };
            if let Some(byte) = folded.find(&picker.query) {
                let (from, len) = (folded[..byte].chars().count(), picker.query.chars().count());
                let bg = if current { FIND_CURRENT_BG } else { FIND_BG };
                mark_span(buf, (x + 1, y, right), 0, (from, from + len), Style::new().fg(Color::Black).bg(bg));
            }
        }
    }

    let y = panel.bottom() - 2;
    let found = (0..picker.items.len()).filter(|&index| picker.matches(index)).count();
    if picker.typing || !picker.query.is_empty() {
        let x = put(buf, x0, y, right, "find:", base.fg(ACCENT).add_modifier(Modifier::BOLD));
        let x = put(buf, x + 1, y, right, &picker.query, base);
        if picker.typing {
            put(buf, x, y, right, "▏", base.fg(ACCENT));
        }
        let status = match found {
            0 => "no match".to_string(),
            1 => "1 match".to_string(),
            found => format!("{found} matches · n N"),
        };
        put_right(buf, x + 2, y, right.saturating_sub(1), &status, base.fg(DIM));
    } else {
        put(buf, x0, y, right, "Space check · v all or none · / search", base.fg(DIM));
    }
}

/// Champ de recherche, tout en bas : la saisie en cours, sinon la recherche appliquée
/// et le nombre de commits trouvés.
fn draw_search_bar(buf: &mut Buffer, app: &App, area: Rect) {
    // La recherche dans le code du diff ouvert passe devant celle des commits.
    let (label, query, editing, status) = if let Some((query, editing, current, count)) = app.code_find() {
        let status = find_status(query, current, count);
        ("find:".to_string(), query, editing, status)
    } else {
        let (kind, query, editing) = match (&app.prompt, &app.filter) {
            (Some(Prompt::Input { kind, query }), _) => (*kind, query.as_str(), true),
            (_, Some(filter)) => (filter.kind, filter.query.as_str(), false),
            _ => return,
        };
        // À droite : le nombre de commits trouvés, quand la liste répond bien au texte affiché.
        let applied = app.filter.as_ref().is_some_and(|f| f.kind == kind && f.query == query.trim());
        let status = if applied {
            match app.store.len() {
                _ if app.log_error.is_some() => "git error".to_string(),
                _ if app.stale => "searching…".to_string(),
                n if !app.log_done => format!("searching… {}", thousands(n)),
                0 => "no match".to_string(),
                1 => "1 match".to_string(),
                n => format!("{} matches", thousands(n)),
            }
        } else if editing && !kind.is_live() {
            // Trop lourde pour suivre la frappe : cette recherche attend la validation.
            "Enter to search".to_string()
        } else {
            String::new()
        };
        (format!("{}:", kind.label()), query, editing, status)
    };
    draw_find_bar(buf, area, &label, query, editing, &status);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Couleur de la palette à 256 teintes la plus proche, comme la choisit un
    /// terminal sans 24 bits : le cube 6×6×6 ou la rampe de gris.
    fn reduced(color: Color) -> [i32; 3] {
        let Color::Rgb(r, g, b) = color else { panic!("{color:?} n'est pas une couleur 24 bits") };
        let rgb = [r, g, b].map(i32::from);
        let cube = rgb.map(|v| [0, 95, 135, 175, 215, 255].into_iter().min_by_key(|level| (level - v).abs()).unwrap());
        let grey = 8 + 10 * ((rgb.iter().sum::<i32>() / 3 - 3) / 10).clamp(0, 23);
        let gap = |to: [i32; 3]| (0..3).map(|i| (to[i] - rgb[i]).pow(2)).sum::<i32>();
        if gap(cube) <= gap([grey; 3]) { cube } else { [grey; 3] }
    }

    #[test]
    fn syntax_tones_survive_256_colours() {
        // Les ajouts restent verts, les retraits rouges, jamais gris.
        for add in [SYNTAX_TONES.add, SYNTAX_TONES.add_mark] {
            let [r, g, b] = reduced(add);
            assert!(g >= 95 && r == 0 && b == 0, "{add:?} → {:?}", [r, g, b]);
        }
        for del in [SYNTAX_TONES.del, SYNTAX_TONES.del_mark] {
            let [r, g, b] = reduced(del);
            assert!(r >= 95 && g == 0 && b == 0, "{del:?} → {:?}", [r, g, b]);
        }
        // L'ancien vert des ajouts s'y perdait.
        assert_eq!(reduced(Color::Rgb(0, 40, 0)), [18; 3]);
    }

    /// Un marqueur doit se détacher du fond de la ligne qui le porte, et c'est en
    /// clarté perçue que cela se mesure, non en crans de la rampe : le vert y
    /// gagne vingt-neuf points d'un seul cran, là où le rouge en gagne neuf —
    /// c'est tout le défaut qu'avait l'ancienne palette. Les quatre paires d'à
    /// présent valent 26 et 29.
    #[test]
    fn a_mark_stands_out_from_its_line() {
        let pairs = [
            (SYNTAX_TONES.add, SYNTAX_TONES.add_mark),
            (SYNTAX_TONES.del, SYNTAX_TONES.del_mark),
            (TONES.add, TONES.add_mark),
            (TONES.del, TONES.del_mark),
        ];
        // Une couleur indexée est déjà dans la rampe : on lit ses trois crans.
        let shown = |colour: Color| match colour {
            Color::Indexed(number) => {
                let number = i32::from(number) - 16;
                [number / 36, (number / 6) % 6, number % 6].map(|level| [0, 95, 135, 175, 215, 255][level as usize])
            }
            other => reduced(other),
        };
        // Clarté perçue d'une couleur, en millièmes pour rester entière.
        let glow = |[r, g, b]: [i32; 3]| (2126 * r + 7152 * g + 722 * b) / 10000;
        for (line, mark) in pairs {
            let (seen, marked) = (shown(line), shown(mark));
            let step = glow(marked) - glow(seen);
            assert!(step >= 20, "{line:?} et {mark:?} se ressemblent trop : {step} points de clarté");
        }
        // L'ancienne paire rouge, celle qui ne se voyait pas.
        assert_eq!(glow(shown(Color::Indexed(88))) - glow(shown(Color::Indexed(52))), 8);
    }

    #[test]
    fn long_paths_keep_their_end() {
        assert_eq!(tail("src/ui/diff_view.rs", 12), "…iff_view.rs");
        assert_eq!(tail("src/app.rs", 40), "src/app.rs");
    }

    #[test]
    fn thousands_are_grouped() {
        assert_eq!(thousands(9), "9");
        assert_eq!(thousands(1_234_567), "1,234,567");
    }
}
