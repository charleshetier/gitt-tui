//! Tests de bout en bout de `gitmerge` : un vrai dépôt temporaire, une vraie
//! fusion en conflit, un terminal simulé.

use std::path::{Path, PathBuf};
use std::process::Command;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use ratatui::layout::Position;
use ratatui::style::Color;

use crate::ai::{Elsewhere, Idea, Proposal};
use crate::kit::edit::Mode;
use crate::kit::git::Repo;
use crate::kit::term::Screen;
use crate::merge::app::{Action, App, FileState};
use crate::merge::model::{Doc, Kind};
use crate::merge::keys::on_key;
use crate::merge::ui;

fn git(dir: &Path, args: &[&str]) -> bool {
    run_git(dir, args).status.success()
}

fn git_out(dir: &Path, args: &[&str]) -> String {
    String::from_utf8_lossy(&run_git(dir, args).stdout).into_owned()
}

fn run_git(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=Alice", "-c", "user.email=alice@example.com"])
        .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
        .args(args)
        .output()
        .expect("git doit être dans le PATH")
}

fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    let buffer = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        for x in 0..width {
            out.push_str(buffer[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

/// Frappe des touches : chaque caractère de `keys` est une touche.
fn press(app: &mut App, keys: &str) {
    for c in keys.chars() {
        key(app, KeyCode::Char(c));
    }
}

fn key(app: &mut App, code: KeyCode) {
    if let Some(action) = on_key(app, KeyEvent::new(code, KeyModifiers::NONE)) {
        app.apply(action);
    }
}

fn alt(app: &mut App, c: char) {
    assert!(app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT)), "Alt+{c} doit agir");
}

fn ctrl(app: &mut App, c: char) {
    if let Some(action) = on_key(app, KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)) {
        app.apply(action);
    }
}

/// Un fichier de plus dans le dépôt : nom, base, notre version, la leur ; `None` le supprime.
type Versions<'a> = (&'a str, &'a str, Option<&'a str>, Option<&'a str>);

const BASE: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n";

/// Une fusion de `feature` dans `main` arrêtée sur ses conflits. `a.txt` : un
/// conflit sur la ligne 2, un changement de notre seul côté (ligne 6), un de
/// l'autre (une ligne ajoutée à la fin). `b.txt` : un conflit. `files` ajoute
/// d'autres fichiers.
fn make_conflict(name: &str, files: &[Versions]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gitmerge-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut all = vec![
        ("a.txt", BASE, Some("one\nTWO ours\nthree\nfour\nfive\nSIX\nseven\neight\n"), Some("one\nTWO theirs\nthree\nfour\nfive\nsix\nseven\neight\nnine\n")),
        ("b.txt", "alpha\nbeta\n", Some("alpha\nbeta ours\n"), Some("alpha\nbeta theirs\n")),
    ];
    all.extend_from_slice(files);
    let write = |pick: fn(&Versions) -> Option<String>| {
        for file in &all {
            match pick(file) {
                Some(text) => {
                    std::fs::create_dir_all(dir.join(file.0).parent().unwrap()).unwrap();
                    std::fs::write(dir.join(file.0), text).unwrap();
                }
                None => drop(std::fs::remove_file(dir.join(file.0))),
            }
        }
    };
    assert!(git(&dir, &["init", "-q", "-b", "main"]));
    write(|file| Some(file.1.to_string()));
    assert!(git(&dir, &["add", "-A"]) && git(&dir, &["commit", "-q", "-m", "Base"]));
    assert!(git(&dir, &["checkout", "-q", "-b", "feature"]));
    write(|file| file.3.map(str::to_string));
    assert!(git(&dir, &["add", "-A"]) && git(&dir, &["commit", "-q", "-m", "Theirs"]));
    assert!(git(&dir, &["checkout", "-q", "main"]));
    write(|file| file.2.map(str::to_string));
    assert!(git(&dir, &["add", "-A"]) && git(&dir, &["commit", "-q", "-m", "Ours"]));
    assert!(!git(&dir, &["merge", "feature"]), "la fusion doit s'arrêter sur un conflit");
    dir
}

fn open(dir: &Path) -> App {
    App::open(Repo::open(dir).unwrap(), true, false).unwrap()
}

fn text(app: &App) -> String {
    app.sheet().expect("un fichier ouvert").doc.text()
}

/// Les segments se suivent sans trou ni chevauchement, de chaque côté.
fn check(doc: &Doc) {
    let (mut left, mut right) = (0, 0);
    for seg in &doc.segs {
        assert_eq!((seg.left.start, seg.right.start), (left, right), "{:?}", doc.segs);
        assert!(seg.rows() > 0, "segment vide : {:?}", doc.segs);
        if seg.kind == Kind::Equal {
            assert_eq!(seg.lines, doc.ours[seg.left.clone()]);
            assert_eq!(seg.lines, doc.theirs[seg.right.clone()]);
        }
        (left, right) = (seg.left.end, seg.right.end);
    }
    assert_eq!((left, right), (doc.ours.len(), doc.theirs.len()));
}

#[test]
fn opens_on_the_first_conflict() {
    let dir = make_conflict("open", &[]);
    let mut app = open(&dir);
    let view = screen(&mut app, 120, 16);
    assert!(view.contains("merge: feature → main"), "{view}");
    assert!(view.contains("file 1/2"), "{view}");
    assert!(view.contains("ours · main") && view.contains("theirs · feature") && view.contains("result · a.txt"), "{view}");
    assert!(view.contains("1 conflict"), "{view}");
    // Le conflit garde la base au milieu, entre les deux côtés et leurs flèches.
    let row = view.lines().find(|line| line.contains("TWO ours")).expect("la ligne du conflit");
    assert!(row.contains("2 TWO ours") && row.contains("»│  2 two") && row.contains("│«  2 TWO theirs"), "{row}");
    // Les changements d'un seul côté sont déjà dans le résultat.
    assert_eq!(text(&app), "one\ntwo\nthree\nfour\nfive\nSIX\nseven\neight\nnine\n");
    let sheet = app.sheet().unwrap();
    assert_eq!((sheet.row, sheet.unresolved()), (1, 1));
    // La ligne ajoutée par l'autre côté n'a rien en face à gauche.
    assert!(view.lines().any(|line| line.contains("│  9 nine") && line.contains("«  9 nine")), "{view}");
    assert!(view.contains(" NORMAL ") && view.contains("conflict") && view.contains("> ours"), "{view}");
    check(&sheet.doc);
    let _ = std::fs::remove_dir_all(dir);
}

/// Un commit qui n'est la tête d'aucune branche dit dans laquelle il se tient,
/// de chaque côté : pendant un rebase, HEAD est détaché et ce qui arrive est un
/// commit du milieu de la branche rejouée.
#[test]
fn each_side_names_the_branch_of_its_commit() {
    let dir = std::env::temp_dir().join(format!("gitmerge-test-sides-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let commit = |text: &str, message: &str| {
        std::fs::write(dir.join("a.txt"), text).unwrap();
        assert!(git(&dir, &["add", "-A"]) && git(&dir, &["commit", "-q", "-m", message]), "{message}");
    };
    let short = |rev: &str| git_out(&dir, &["rev-parse", "--short=7", rev]).trim().to_string();
    assert!(git(&dir, &["init", "-q", "-b", "main"]));
    commit(BASE, "Base");
    assert!(git(&dir, &["checkout", "-q", "-b", "feature"]));
    commit(&BASE.replace("two", "TWO theirs"), "Theirs, first");
    commit(&BASE.replace("two", "TWO theirs").replace("eight", "EIGHT theirs"), "Theirs, second");
    assert!(git(&dir, &["checkout", "-q", "main"]));
    commit(&BASE.replace("two", "TWO ours").replace("eight", "EIGHT ours"), "Ours");
    // Deux branches s'arrêtent sur la tête de main : celle qu'on nomme en
    // lançant le rebase l'emporte, pas la première de l'alphabet.
    assert!(git(&dir, &["branch", "abc", "main"]));
    let (first, main) = (short("feature~1"), short("main"));

    // Le rebase s'arrête sur le premier commit : HEAD est la tête de main.
    assert!(git(&dir, &["checkout", "-q", "feature"]) && !git(&dir, &["rebase", "main"]));
    let mut app = open(&dir);
    let view = screen(&mut app, 140, 12);
    assert!(view.contains(&format!("rebase: {first} (feature) → {main} (main)")), "{view}");
    assert!(view.contains(&format!("ours · {main} (main)")) && view.contains(&format!("theirs · {first} (feature)")), "{view}");

    // Le conflit réglé, il s'arrête sur le second, la tête de la branche ; de
    // notre côté, le commit déjà rejoué n'est à aucune branche, il est posé sur main.
    std::fs::write(dir.join("a.txt"), BASE.replace("two", "TWO both").replace("eight", "EIGHT ours")).unwrap();
    assert!(git(&dir, &["add", "-A"]) && !git(&dir, &["-c", "core.editor=true", "rebase", "--continue"]));
    assert_ne!(short("REBASE_HEAD"), first);
    press(&mut app, "R");
    let view = screen(&mut app, 140, 12);
    assert!(view.contains(&format!("rebase: feature → {} (onto main)", short("HEAD"))), "{view}");
    assert!(view.contains(&format!("ours · {} (onto main)", short("HEAD"))) && view.contains("theirs · feature "), "{view}");
    // Sur une colonne étroite, c'est la fin du nom qui reste : la branche.
    let view = screen(&mut app, 60, 12);
    assert!(view.contains("ours · … main) ─"), "{view}");
    assert!(git(&dir, &["rebase", "--abort"]));

    // Un commit repris seul : il vient du milieu de feature.
    assert!(git(&dir, &["checkout", "-q", "main"]) && !git(&dir, &["cherry-pick", &first]));
    let view = screen(&mut open(&dir), 140, 12);
    assert!(view.contains(&format!("cherry-pick: {first} (feature) → main")), "{view}");
    assert!(view.contains("ours · main ") && view.contains(&format!("theirs · {first} (feature)")), "{view}");
    assert!(git(&dir, &["cherry-pick", "--abort"]));

    // Une fusion nomme ses deux têtes par leur branche ; quand deux branches
    // s'arrêtent sur le même commit, c'est celle qu'on a fusionnée.
    assert!(!git(&dir, &["merge", "feature"]));
    let view = screen(&mut open(&dir), 140, 12);
    assert!(view.contains("merge: feature → main") && view.contains("theirs · feature "), "{view}");
    assert!(git(&dir, &["merge", "--abort"]) && git(&dir, &["branch", "abd", "feature"]));
    assert!(!git(&dir, &["merge", "feature"]));
    assert!(screen(&mut open(&dir), 140, 12).contains("merge: feature → main"));
    assert!(git(&dir, &["merge", "--abort"]) && !git(&dir, &["merge", "abd"]));
    assert!(screen(&mut open(&dir), 140, 12).contains("merge: abd → main"));
    // HEAD détaché hors d'un rebase : son commit, et la branche qui le porte.
    assert!(git(&dir, &["merge", "--abort"]) && git(&dir, &["branch", "-D", "abc", "abd"]));
    assert!(git(&dir, &["checkout", "-q", "--detach", "main"]) && !git(&dir, &["merge", &first]));
    let view = screen(&mut open(&dir), 140, 12);
    assert!(view.contains(&format!("merge: {first} (feature) → {main} (main)")), "{view}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn taking_sides_undo_and_redo() {
    let dir = make_conflict("take", &[]);
    let mut app = open(&dir);
    press(&mut app, ">");
    assert!(text(&app).starts_with("one\nTWO ours\nthree"));
    assert_eq!(app.sheet().unwrap().unresolved(), 0);
    assert_eq!(app.flash(), Some("Took ours · no conflict left: Ctrl+S saves, S stages"));
    // L'autre côté s'ajoute à la suite ; repris seul, il remplace tout.
    press(&mut app, "<");
    assert!(text(&app).starts_with("one\nTWO ours\nTWO theirs\nthree"));
    assert_eq!(app.flash(), Some("Added theirs below · no conflict left: Ctrl+S saves, S stages"));
    press(&mut app, "<");
    assert!(text(&app).starts_with("one\nTWO theirs\nthree"));
    press(&mut app, "uu");
    assert!(text(&app).starts_with("one\nTWO ours\nthree"));
    press(&mut app, "u");
    assert!(text(&app).starts_with("one\ntwo\nthree"));
    assert_eq!(app.sheet().unwrap().unresolved(), 1);
    press(&mut app, "u");
    assert_eq!(app.flash(), Some("Already at the oldest change"));
    ctrl(&mut app, 'r');
    assert!(text(&app).starts_with("one\nTWO ours\nthree"));
    // Un changement pris d'office se défait en prenant l'autre côté : la base revient.
    press(&mut app, "}");
    assert_eq!(app.sheet().unwrap().line(), Some("SIX"));
    press(&mut app, "<");
    assert!(text(&app).contains("five\nsix\nseven"));
    assert_eq!(app.flash(), Some("Took theirs"));
    press(&mut app, "}}");
    assert_eq!(app.flash(), Some("No more changes"));
    press(&mut app, "{{");
    assert_eq!(app.sheet().unwrap().line(), Some("TWO ours"));
    // `n` va au conflit suivant, en boucle. Il n'en reste aucun.
    press(&mut app, "n");
    assert_eq!(app.flash(), Some("No conflict left in this file"));
    // Tant qu'il attend, `n` y ramène d'où qu'on soit.
    press(&mut app, "{{{{{uu");
    assert_eq!(app.sheet().unwrap().unresolved(), 1);
    press(&mut app, "GnN");
    assert_eq!(app.sheet().unwrap().line(), Some("two"));
    // Hors d'un bloc, il n'y a rien à prendre.
    press(&mut app, "g>");
    assert_eq!(app.flash(), Some("No change under the cursor"));
    check(&app.sheet().unwrap().doc);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_result_is_edited_in_insert_mode() {
    let dir = make_conflict("edit", &[]);
    let mut app = open(&dir);
    // `Espace` garde la base ; `A` écrit à la fin de la ligne.
    press(&mut app, " ");
    assert_eq!(app.sheet().unwrap().unresolved(), 0);
    press(&mut app, "A");
    assert_eq!(app.mode, Mode::Insert);
    press(&mut app, " and a half");
    key(&mut app, KeyCode::Esc);
    assert_eq!(app.mode, Mode::Normal);
    assert_eq!(app.sheet().unwrap().line(), Some("two and a half"));
    // En insertion, les lettres des commandes s'écrivent.
    press(&mut app, "o");
    press(&mut app, "x > q");
    key(&mut app, KeyCode::Enter);
    press(&mut app, "next");
    key(&mut app, KeyCode::Esc);
    assert!(text(&app).starts_with("one\ntwo and a half\nx > q\nnext\nthree"), "{}", text(&app));
    // Toute une saisie se défait d'un coup.
    press(&mut app, "u");
    assert!(text(&app).starts_with("one\ntwo and a half\nthree"));
    ctrl(&mut app, 'r');
    press(&mut app, "dd");
    assert!(text(&app).starts_with("one\ntwo and a half\nx > q\nthree"), "{}", text(&app));
    // Le retour arrière en début de ligne la joint à la précédente.
    press(&mut app, "kI");
    key(&mut app, KeyCode::Backspace);
    key(&mut app, KeyCode::Esc);
    assert!(text(&app).starts_with("one\ntwo and a halfx > q\nthree"), "{}", text(&app));
    // Une saisie sans frappe ne laisse rien à défaire.
    press(&mut app, "i");
    key(&mut app, KeyCode::Esc);
    press(&mut app, "u");
    assert!(text(&app).starts_with("one\ntwo and a half\nx > q\nthree"), "{}", text(&app));
    // Une ligne ouverte reprend le retrait de celle d'où l'on vient.
    press(&mut app, "ggI");
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Esc);
    press(&mut app, "o");
    press(&mut app, "in");
    key(&mut app, KeyCode::Esc);
    assert!(text(&app).starts_with("\tone\n\tin\n"), "{}", text(&app));
    let view = screen(&mut app, 120, 16);
    assert!(view.contains("edited by hand") && view.contains("not saved"), "{view}");
    check(&app.sheet().unwrap().doc);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_caret_is_a_bar_while_typing() {
    let dir = make_conflict("caret", &[]);
    let mut app = open(&dir);
    // En mode normal, le curseur est peint sur le caractère : le terminal n'en montre pas.
    assert!(!app.caret_bar());
    let caret = |app: &mut App| -> Position {
        let mut terminal = Terminal::new(TestBackend::new(120, 14)).unwrap();
        terminal.draw(|frame| ui::draw(frame, app)).unwrap();
        terminal.get_cursor_position().unwrap()
    };

    // En insertion, c'est celui du terminal, posé là où le caractère s'écrira.
    press(&mut app, ">A");
    assert!(app.caret_bar());
    let first = caret(&mut app);
    press(&mut app, "xy");
    let after = caret(&mut app);
    assert_eq!((after.x, after.y), (first.x + 2, first.y));

    // Esc rend le mode normal, et le curseur son pavé peint.
    key(&mut app, KeyCode::Esc);
    assert!(!app.caret_bar());
    // En mode normal, les touches sont des commandes : la recherche a son champ.
    press(&mut app, "/");
    assert!(app.prompt.is_some() && !app.caret_bar());
    key(&mut app, KeyCode::Esc);
    press(&mut app, "i");
    assert!(app.caret_bar());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn saving_writes_the_file_and_staging_resolves_it() {
    let dir = make_conflict("save", &[]);
    let mut app = open(&dir);
    // Tant qu'un conflit attend, le fichier n'est pas remis à git.
    press(&mut app, "S");
    assert_eq!(app.flash(), Some("1 conflict left: take a side, or Space keeps the result as it is"));
    assert!(git_out(&dir, &["ls-files", "-u"]).contains("a.txt"));
    press(&mut app, ">");
    ctrl(&mut app, 's');
    let saved = "one\nTWO ours\nthree\nfour\nfive\nSIX\nseven\neight\nnine\n";
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), saved);
    assert_eq!(app.flash(), Some("Saved a.txt · S stages it"));
    // Écrire ne règle rien pour git : il faut le demander.
    assert!(git_out(&dir, &["ls-files", "-u"]).contains("a.txt"));
    assert!(screen(&mut app, 120, 16).contains(" saved "));
    press(&mut app, "S");
    assert!(!git_out(&dir, &["ls-files", "-u"]).contains("a.txt"));
    assert_eq!(app.flash(), Some("Staged a.txt · 1 file left"));
    // Le fichier suivant qui reste à régler s'ouvre.
    assert_eq!(app.current, 1);
    let view = screen(&mut app, 120, 16);
    assert!(view.contains("file 2/2 · 1 staged") && view.contains("result · b.txt"), "{view}");
    // `S` écrit le résultat s'il ne l'est pas encore.
    press(&mut app, "<S");
    assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "alpha\nbeta theirs\n");
    assert_eq!(git_out(&dir, &["ls-files", "-u"]), "");
    assert_eq!(app.flash(), Some("Staged b.txt · all is resolved: gitchange shows what you decided, git commit concludes the merge"));
    assert!(screen(&mut app, 120, 16).contains("staged"));
    // La fusion se conclut par un commit ordinaire.
    assert!(git(&dir, &["commit", "-q", "--no-edit"]));
    // Relus, les conflits ont disparu.
    press(&mut app, "R");
    assert!(app.files.is_empty());
    assert!(screen(&mut app, 120, 16).contains("No conflicted file left."));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn tab_walks_the_files_and_keeps_their_results() {
    let dir = make_conflict("files", &[]);
    let mut app = open(&dir);
    press(&mut app, ">");
    key(&mut app, KeyCode::Tab);
    assert_eq!(app.current, 1);
    assert_eq!(text(&app), "alpha\nbeta\n");
    key(&mut app, KeyCode::Tab);
    assert_eq!((app.current, app.flash()), (1, Some("Last conflicted file · f opens another file beside")));
    // `n` reste dans le fichier : il va à son conflit.
    press(&mut app, "gn");
    assert_eq!((app.current, app.sheet().unwrap().line()), (1, Some("beta")));
    // Le résultat du premier fichier attend, sans être écrit.
    key(&mut app, KeyCode::BackTab);
    assert!(text(&app).starts_with("one\nTWO ours"));
    key(&mut app, KeyCode::BackTab);
    assert_eq!((app.current, app.flash()), (0, Some("First conflicted file")));
    assert!(std::fs::read_to_string(dir.join("a.txt")).unwrap().contains("<<<<<<<"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn search_highlights_and_moves_the_cursor() {
    let dir = make_conflict("find", &[]);
    let mut app = open(&dir);
    press(&mut app, "/e");
    let view = screen(&mut app, 120, 16);
    // La saisie suit le curseur : la première occurrence après lui, la deuxième du fichier.
    assert!(view.contains("find: e") && view.contains("match 2/8"), "{view}");
    assert_eq!(app.sheet().unwrap().line(), Some("three"));
    press(&mut app, "ight");
    key(&mut app, KeyCode::Enter);
    let sheet = app.sheet().unwrap();
    assert_eq!((sheet.line(), sheet.col), (Some("eight"), 0));
    assert_eq!(sheet.find.as_ref().map(|find| find.hits.len()), Some(1));
    // `n` parcourt alors les occurrences, pas les conflits.
    press(&mut app, "/");
    key(&mut app, KeyCode::Esc);
    press(&mut app, "/I");
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.sheet().unwrap().line(), Some("SIX"));
    press(&mut app, "n");
    assert_eq!((app.current, app.sheet().unwrap().line()), (0, Some("SIX")));
    // Sans majuscule, la casse ne compte pas ; la recherche suit les modifications.
    press(&mut app, "/t");
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.sheet().unwrap().find.as_ref().unwrap().hits.len(), 3);
    press(&mut app, "g>");
    press(&mut app, "}>");
    assert_eq!(app.sheet().unwrap().find.as_ref().unwrap().hits.len(), 3, "{}", text(&app));
    press(&mut app, "N");
    assert_eq!(app.sheet().unwrap().line(), Some("eight"));
    // Une recherche sans résultat ne reste pas ; Esc retire celle en place.
    press(&mut app, "/zzz");
    assert!(screen(&mut app, 120, 16).contains("no match"));
    key(&mut app, KeyCode::Enter);
    assert!(app.sheet().unwrap().find.is_none());
    press(&mut app, "/o");
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Esc);
    assert!(app.sheet().unwrap().find.is_none());
    // La recherche retirée, `n` revient aux conflits ; `Tab` change de fichier dans tous les cas.
    press(&mut app, "un");
    assert_eq!((app.current, app.sheet().unwrap().line()), (0, Some("two")));
    key(&mut app, KeyCode::Tab);
    assert_eq!(app.current, 1);
    let _ = std::fs::remove_dir_all(dir);
}

/// Un fichier dont les deux conflits se fusionnent mot à mot : chaque côté a
/// changé des mots différents de la même ligne.
const SIMPLE: (&str, &str, Option<&str>, Option<&str>) = (
    "w.txt",
    "let total = sum(items);\nmid\nfn draw(a, b) {\n",
    Some("let total = sum(items, 0);\nmid\nfn draw(a, b, c) {\n"),
    Some("let count = sum(items);\nmid\nfn paint(a, b) {\n"),
);

#[test]
fn simple_conflicts_merge_word_to_word() {
    let dir = make_conflict("simple", &[SIMPLE]);
    let mut app = open(&dir);
    // Les deux côtés ont changé le même mot dans a.txt : rien ne se fusionne.
    press(&mut app, "m");
    assert_eq!(app.flash(), Some("The two sides changed the same words here"));
    press(&mut app, "g m");
    assert_eq!(app.flash(), Some("No pending conflict under the cursor"));
    press(&mut app, "M");
    assert_eq!(app.flash(), Some("No conflict in this file merges word to word"));
    assert!(!app.sheet().unwrap().dirty, "rien n'a bougé");

    // w.txt : le conflit s'annonce comme simple, et `m` le règle.
    for _ in 0..3 {
        key(&mut app, KeyCode::Tab);
    }
    let view = screen(&mut app, 120, 16);
    assert!(view.contains("result · w.txt") && view.contains("2 conflicts"), "{view}");
    assert!(view.contains("simple conflict") && view.contains("m merge"), "{view}");
    press(&mut app, "m");
    assert_eq!(app.flash(), Some("Merged a conflict word to word · 1 conflict left"));
    // Seul le bloc sous le curseur : le second conflit garde encore la base.
    assert_eq!(text(&app), "let count = sum(items, 0);\nmid\nfn draw(a, b) {\n");
    // Réglé, le bloc garde les deux côtés : `>` et `<` restent possibles.
    assert_eq!(app.sheet().unwrap().unresolved(), 1);
    assert!(screen(&mut app, 120, 16).contains("conflict, settled"));
    press(&mut app, "u");
    assert_eq!(text(&app), "let total = sum(items);\nmid\nfn draw(a, b) {\n");

    // `M` règle les deux d'un coup, en un seul pas à défaire.
    press(&mut app, "M");
    assert_eq!(app.flash(), Some("Merged 2 conflicts word to word · no conflict left: Ctrl+S saves, S stages"));
    assert_eq!(text(&app), "let count = sum(items, 0);\nmid\nfn paint(a, b, c) {\n");
    press(&mut app, "u");
    assert_eq!((app.sheet().unwrap().unresolved(), text(&app).as_str()), (2, "let total = sum(items);\nmid\nfn draw(a, b) {\n"));
    ctrl(&mut app, 'r');
    // Enregistré puis remis à git comme les autres.
    press(&mut app, "S");
    assert_eq!(std::fs::read_to_string(dir.join("w.txt")).unwrap(), "let count = sum(items, 0);\nmid\nfn paint(a, b, c) {\n");
    assert!(!git_out(&dir, &["ls-files", "-u"]).contains("w.txt"));
    let _ = std::fs::remove_dir_all(dir);
}

/// Un fichier dont les deux côtés changent chacun une ligne d'un même bloc.
const TOUCHED: Versions = (
    "t.txt",
    "one\ntwo is here\nthree is here\nfour\n",
    Some("one\nTWO is here\nthree is here\nfour\n"),
    Some("one\ntwo is here\nTHREE is here\nfour\n"),
);

#[test]
fn a_conflict_colours_only_what_each_side_changed() {
    let dir = make_conflict("touched", &[TOUCHED]);
    let mut app = open(&dir);
    for _ in 0..2 {
        key(&mut app, KeyCode::Tab);
    }
    let (width, height) = (120u16, 14u16);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let buffer = terminal.backend().buffer().clone();
    // Les trois colonnes se partagent la largeur, moins les filets et les flèches.
    let side = (width - 4) / 3;
    let (left, right) = (0..side, width - side..width);
    let text = |y: u16, span: std::ops::Range<u16>| -> String { span.map(|x| buffer[(x, y)].symbol()).collect() };
    let at = |y: u16, span: std::ops::Range<u16>, needle: &str| -> u16 {
        let (from, row) = (span.start, text(y, span.clone()));
        let byte = row.find(needle).unwrap_or_else(|| panic!("{needle} absent de la colonne : {row}"));
        from + row[..byte].chars().count() as u16
    };
    let bg = |y: u16, x: u16| buffer[(x, y)].bg;
    let first = (0..height).find(|&y| text(y, left.clone()).contains("TWO")).expect("la ligne changée par notre côté");

    // Le bloc fait deux rangées, et chaque côté n'en a changé qu'une. Les trois
    // teintes se distinguent : le bloc, la ligne changée, les mots qui diffèrent.
    let second = first + 1;
    let block = bg(first, at(first, right.clone(), "two"));
    let line = bg(second, at(second, right.clone(), "here"));
    let word = bg(second, at(second, right.clone(), "THREE"));
    assert_eq!(block, bg(second, at(second, left.clone(), "three")), "la ligne qu'un côté n'a pas touchée garde le ton du bloc");
    assert_eq!(line, bg(first, at(first, left.clone(), "here")), "la ligne changée monte d'un ton");
    assert_eq!(word, bg(first, at(first, left.clone(), "TWO")), "et le mot qui diffère encore d'un ton");
    assert_eq!(3, [block, line, word].iter().collect::<std::collections::HashSet<_>>().len(), "{block:?} {line:?} {word:?}");
    // Hors du bloc, aucune teinte.
    let outside = (0..height).find(|&y| text(y, left.clone()).contains("one")).expect("une ligne commune");
    assert_eq!(bg(outside, at(outside, left.clone(), "one")), Color::Reset);

    // Une fois un côté pris, le bloc est réglé et le résultat porte sa couleur.
    press(&mut app, "<");
    assert_eq!(app.sheet().unwrap().doc.text(), "one\ntwo is here\nTHREE is here\nfour\n");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn quitting_asks_before_losing_a_result() {
    let dir = make_conflict("quit", &[]);
    let mut app = open(&dir);
    press(&mut app, ">q");
    assert!(!app.should_quit);
    let view = screen(&mut app, 120, 16);
    assert!(view.contains("1 result is not saved. Quit and lose them? y: quit, any other key: stay"), "{view}");
    // Toute autre touche annule, sans rien faire d'autre.
    press(&mut app, "<");
    assert!(app.confirm.is_none() && text(&app).starts_with("one\nTWO ours\nthree"));
    press(&mut app, "R");
    assert!(screen(&mut app, 120, 16).contains("Read again from git and lose them?"));
    press(&mut app, "y");
    assert!(text(&app).starts_with("one\ntwo\nthree"));
    assert_eq!(app.flash(), Some("2 conflicted files"));
    // Sans rien à perdre, `q` quitte aussitôt.
    press(&mut app, "q");
    assert!(app.should_quit);
    let mut app = open(&dir);
    press(&mut app, ">qy");
    assert!(app.should_quit);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn files_it_cannot_merge_are_shown_as_such() {
    let dir = make_conflict(
        "refused",
        &[("c.txt", "x\n", None, Some("x theirs\n")), ("d.bin", "a\0b\n", Some("a\0ours\n"), Some("a\0theirs\n")), ("e.txt", "", Some("new ours\n"), Some("new theirs\n"))],
    );
    let mut app = open(&dir);
    assert_eq!(app.files.len(), 5);
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Tab);
    let view = screen(&mut app, 120, 16);
    assert!(view.contains("This conflict cannot be resolved here: our side deleted this file."), "{view}");
    assert!(view.contains("result · c.txt"), "{view}");
    // Les touches d'édition n'y font rien.
    press(&mut app, "ix>");
    assert_eq!(app.mode, Mode::Normal);
    key(&mut app, KeyCode::Tab);
    assert!(matches!(&app.files[3].state, FileState::Refused(why) if why == "this is a binary file"));
    // Un fichier vide à la base : tout ce que chaque côté y a mis est en conflit.
    key(&mut app, KeyCode::Tab);
    assert_eq!((app.sheet().unwrap().unresolved(), text(&app).as_str()), (1, ""));
    press(&mut app, "><");
    assert_eq!(text(&app), "new ours\nnew theirs\n");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_mouse_takes_a_side_and_puts_the_cursor() {
    let dir = make_conflict("mouse", &[]);
    let mut app = open(&dir);
    let view = screen(&mut app, 120, 16);
    let y = view.lines().position(|line| line.contains("TWO theirs")).unwrap() as u16;
    let hit = app.hit.clone();
    app.apply(Action::Click(Position::new(hit.right_gutter, y)));
    assert!(text(&app).starts_with("one\nTWO theirs\nthree"));
    // Un clic dans le résultat y pose le curseur, à la colonne visée.
    screen(&mut app, 120, 16);
    let y = view.lines().position(|line| line.contains("seven")).unwrap() as u16;
    app.apply(Action::Click(Position::new(app.hit.code.0 + 2, y)));
    let sheet = app.sheet().unwrap();
    assert_eq!((sheet.line(), sheet.col), (Some("seven"), 2));
    // Une flèche n'existe que du côté qui a changé.
    let y = view.lines().position(|line| line.contains("SIX")).unwrap() as u16;
    app.apply(Action::Click(Position::new(hit.right_gutter, y)));
    assert!(text(&app).contains("SIX"));
    app.apply(Action::Click(Position::new(hit.left_gutter, y)));
    assert!(text(&app).contains("SIX"));
    app.apply(Action::Scroll(3));
    assert!(app.sheet().unwrap().row >= app.sheet().unwrap().top);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn long_lines_wrap_or_scroll() {
    let long = "a long line: ".repeat(20);
    let (ours, theirs) = (format!("{long}ours\nend\n"), format!("{long}theirs\nend\n"));
    let dir = make_conflict("wrap", &[("z.txt", "short\nend\n", Some(&ours), Some(&theirs))]);
    let mut app = open(&dir);
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Tab);
    press(&mut app, ">");
    let cut = screen(&mut app, 120, 24);
    assert_eq!(cut.matches("a long line").count(), 3 * 2, "{cut}");
    // À la fin de la ligne, la vue a défilé de côté pour montrer le curseur.
    press(&mut app, "$");
    assert!(screen(&mut app, 120, 24).contains("line: ours"));
    assert!(app.sheet().unwrap().x > 0);
    press(&mut app, "z");
    let wrapped = screen(&mut app, 120, 24);
    assert!(wrapped.matches("a long line").count() > 30, "{wrapped}");
    assert!(wrapped.contains("line: ours") && wrapped.contains("line: theirs"), "{wrapped}");
    // « end » passe sous toutes les lignes d'écran de la ligne repliée.
    let (first, last) = (wrapped.lines().position(|line| line.contains("  1 a long")).unwrap(), wrapped.lines().position(|line| line.contains("  2 end")).unwrap());
    assert!(last - first >= 7, "{wrapped}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn any_keys_at_any_size_keep_the_document_sound() {
    let dir = make_conflict("fuzz", &[("e.txt", "", Some("new ours\n"), Some("new theirs\n"))]);
    let keys = [
        KeyCode::Char('j'), KeyCode::Char('k'), KeyCode::Char('>'), KeyCode::Char('<'), KeyCode::Char('x'), KeyCode::Char('i'),
        KeyCode::Char('a'), KeyCode::Char('o'), KeyCode::Char('O'), KeyCode::Char('d'), KeyCode::Char('u'), KeyCode::Char('A'),
        KeyCode::Char(' '), KeyCode::Char('}'), KeyCode::Char('{'), KeyCode::Char('G'), KeyCode::Char('g'), KeyCode::Char('w'),
        KeyCode::Char('n'), KeyCode::Char('N'), KeyCode::Char('l'), KeyCode::Char('h'), KeyCode::Char('$'), KeyCode::Char('z'),
        KeyCode::Char('b'), KeyCode::Char('e'), KeyCode::BackTab, KeyCode::Char('m'), KeyCode::Char('M'),
        KeyCode::Esc, KeyCode::Enter, KeyCode::Backspace, KeyCode::Delete, KeyCode::Tab, KeyCode::Up, KeyCode::Down, KeyCode::Left,
        KeyCode::Right, KeyCode::Home, KeyCode::End, KeyCode::PageDown, KeyCode::PageUp, KeyCode::Esc, KeyCode::Backspace,
    ];
    let mut seed = 2024u32;
    let mut next = move |below: usize| {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
        (seed >> 16) as usize % below
    };
    for round in 0..6 {
        let mut app = open(&dir);
        for step in 0..500 {
            let code = keys[next(keys.len())];
            if next(40) == 0 {
                ctrl(&mut app, 'r');
            }
            key(&mut app, code);
            if let Some(sheet) = app.sheet() {
                check(&sheet.doc);
                assert!(sheet.row < sheet.doc.rows().max(1), "tour {round}, pas {step}");
            }
            if step % 7 == 0 {
                screen(&mut app, 40 + next(120) as u16, 8 + next(40) as u16);
            }
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Une proposition du modèle : elle entre dans le résultat sans rien décider,
/// s'explique, offre d'autres idées, et se refuse sans laisser de trace.
#[test]
fn a_proposal_is_reviewed_before_it_counts() {
    let dir = make_conflict("proposal", &[]);
    let mut app = open(&dir);
    assert!(matches!(app.files[0].state, FileState::Open(_)), "a.txt s'ouvre sur son conflit");
    let before = text(&app);
    let seg = app.sheet().unwrap().pos().seg;
    let proposal = Proposal {
        block: 0,
        lines: vec!["TWO ours and theirs".to_string()],
        why: "Both sides renamed the same line, for the same reason.".to_string(),
        confidence: "high".to_string(),
        notes: vec!["the helper moved to src/util.rs:88".to_string()],
        elsewhere: Vec::new(),
        ideas: vec![Idea {
            label: "keep ours only".to_string(),
            lines: vec!["TWO ours".to_string()],
            why: "if their rename is being reverted".to_string(),
        }],
        model: "lmstudio/petit".to_string(),
        looked: vec!["grep TWO".to_string()],
    };
    app.open_review(0, &[seg], vec![proposal]);

    // La proposition est dans le résultat, et la ligne d'état dit ce qui l'attend.
    assert!(text(&app).contains("TWO ours and theirs"), "{}", text(&app));
    assert!(app.sheet().unwrap().dirty, "le résultat a changé");
    let shown = screen(&mut app, 120, 16);
    assert!(shown.contains("proposal 1/2 (high confidence)"), "{shown}");
    assert!(shown.contains("Enter keeps it") && shown.contains("Esc refuses"), "{shown}");
    // Le bloc proposé porte sa teinte, dans le résultat et nulle part ailleurs.
    assert_eq!(colour_of(&mut app, "TWO ours and theirs"), Some(Color::Indexed(54)));

    // `e` montre les raisons : pourquoi, ce qu'il reste à vérifier, et l'autre idée.
    press(&mut app, "e");
    let panel = screen(&mut app, 120, 20);
    assert!(panel.contains("Why the model proposes this"), "{panel}");
    assert!(panel.contains("Both sides renamed the same line"), "{panel}");
    assert!(panel.contains("the helper moved to src/util.rs:88"), "{panel}");
    assert!(panel.contains("keep ours only") && panel.contains("grep TWO"), "{panel}");
    press(&mut app, "e");
    assert!(!screen(&mut app, 120, 20).contains("Why the model proposes"), "e referme le panneau");

    // `Tab` passe à l'autre idée, et le résultat suit.
    key(&mut app, KeyCode::Tab);
    assert!(text(&app).contains("TWO ours\n") && !text(&app).contains("TWO ours and theirs"), "{}", text(&app));
    let shown = screen(&mut app, 120, 16);
    assert!(shown.contains("proposal 2/2"), "{shown}");
    key(&mut app, KeyCode::Tab);
    assert!(text(&app).contains("TWO ours and theirs"), "le tour revient à la proposition de tête");

    // `Échap` refuse : le résultat redevient ce qu'il était, et `u` ramène la proposition.
    key(&mut app, KeyCode::Esc);
    assert_eq!(text(&app), before, "refuser ne laisse rien");
    assert!(screen(&mut app, 120, 16).contains("Proposal refused"));
    assert!(app.review.is_none());
    press(&mut app, "u");
    assert!(text(&app).contains("TWO ours and theirs"), "la proposition se défait et se refait");
}

/// Accepter garde les lignes comme une modification de plus : elles ne portent
/// plus la teinte de l'examen, et `u` les défait.
#[test]
fn an_accepted_proposal_is_an_edit_like_any_other() {
    let dir = make_conflict("accepted", &[]);
    let mut app = open(&dir);
    let before = text(&app);
    let seg = app.sheet().unwrap().pos().seg;
    let proposal = Proposal { lines: vec!["TWO settled".to_string()], why: "both meant the same".to_string(), ..Proposal::default() };
    app.open_review(0, &[seg], vec![proposal]);
    assert_eq!(colour_of(&mut app, "TWO settled"), Some(Color::Indexed(54)));
    key(&mut app, KeyCode::Enter);
    assert!(app.review.is_none());
    let shown = screen(&mut app, 120, 16);
    assert!(shown.contains("Proposal kept"), "{shown}");
    assert!(text(&app).contains("TWO settled"));
    // Plus en violet : c'est du résultat comme le reste, et le conflit est réglé.
    assert_ne!(colour_of(&mut app, "TWO settled"), Some(Color::Indexed(54)));
    assert_eq!(app.sheet().unwrap().doc.unresolved(), 0);
    press(&mut app, "u");
    assert_eq!(text(&app), before);
}

/// `Alt+M` ne demande rien sans modèle configuré, ni hors d'un conflit : il le dit.
#[test]
fn asking_without_a_model_says_so() {
    let dir = make_conflict("no-model", &[]);
    let mut app = open(&dir);
    alt(&mut app, 'm');
    let shown = screen(&mut app, 120, 16);
    assert!(shown.contains("no model configured"), "{shown}");
    assert!(app.pending.is_none(), "rien n'est lancé pour rien");
    // Sur un changement d'un seul côté, il n'y a pas de conflit à régler.
    press(&mut app, "}");
    alt(&mut app, 'm');
    let shown = screen(&mut app, 120, 16);
    assert!(shown.contains("No conflict under the cursor"), "{shown}");
}

/// `Alt+N` écrit une consigne de plus avant de demander.
#[test]
fn a_note_can_be_added_to_the_ask() {
    let dir = make_conflict("note", &[]);
    let mut app = open(&dir);
    alt(&mut app, 'n');
    press(&mut app, "garde leur refonte");
    let shown = screen(&mut app, 120, 16);
    assert!(shown.contains("note for the model:") && shown.contains("garde leur refonte"), "{shown}");
    key(&mut app, KeyCode::Esc);
    assert!(app.prompt.is_none(), "Échap abandonne la consigne");
    assert!(!screen(&mut app, 120, 16).contains("note for the model"));
}

/// La couleur de fond de la première cellule d'une ligne du résultat.
fn colour_of(app: &mut App, needle: &str) -> Option<Color> {
    let mut terminal = Terminal::new(TestBackend::new(120, 16)).unwrap();
    terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    let buffer = terminal.backend().buffer().clone();
    let mid = 120 / 3;
    for y in 0..16 {
        let row: String = (0..120).map(|x| buffer[(x, y)].symbol().chars().next().unwrap_or(' ')).collect();
        if let Some(at) = row.find(needle).filter(|at| *at > mid as usize) {
            return Some(buffer[(at as u16, y)].bg);
        }
    }
    None
}

/// Copier-coller dans le résultat, à la manière de vi : `yy` prend la ligne,
/// `p` la repose, et le registre vit même sans presse-papiers système — ce qui
/// est le cas ici, comme sur une machine distante.
#[test]
fn yanking_and_pasting_lines() {
    let dir = make_conflict("yank", &[]);
    let mut app = open(&dir);
    press(&mut app, ">");
    let before = text(&app);
    let line = app.sheet().unwrap().line().unwrap().to_string();

    press(&mut app, "yy");
    assert!(screen(&mut app, 100, 14).contains("Copied"), "la copie se dit");
    press(&mut app, "p");
    let after = text(&app);
    assert_eq!(after.lines().count(), before.lines().count() + 1, "une ligne de plus");
    assert_eq!(after.lines().filter(|shown| *shown == line).count(), 2, "{after}");
    assert_eq!(app.sheet().unwrap().doc.line_number(app.sheet().unwrap().pos()), 2, "le curseur suit la ligne collée");

    // `P` la pose au-dessus, et `u` défait chaque collage.
    press(&mut app, "P");
    assert_eq!(text(&app).lines().filter(|shown| *shown == line).count(), 3);
    press(&mut app, "uu");
    assert_eq!(text(&app), before, "deux collages, deux défaits");
}

/// `v` prend des caractères, `V` des lignes ; `y` copie, `d` coupe, `Échap`
/// abandonne. Les mouvements étendent la sélection puisqu'ils bougent le curseur.
#[test]
fn selecting_by_characters_and_by_lines() {
    let dir = make_conflict("pick", &[]);
    let mut app = open(&dir);
    press(&mut app, ">");
    let before = text(&app);

    // Le mode se nomme, et la sélection se dit dans la ligne d'état.
    press(&mut app, "v");
    assert!(app.pick.is_some());
    let shown = screen(&mut app, 100, 14);
    assert!(shown.contains("VISUAL") && shown.contains("y copies"), "{shown}");
    key(&mut app, KeyCode::Esc);
    assert!(app.pick.is_none(), "Échap abandonne");

    // Les trois premiers caractères, coupés : la ligne en garde la fin.
    let line = app.sheet().unwrap().line().unwrap().to_string();
    press(&mut app, "vll");
    press(&mut app, "d");
    let kept: String = line.chars().skip(3).collect();
    assert_eq!(app.sheet().unwrap().line().unwrap(), kept, "{}", text(&app));
    assert!(screen(&mut app, 100, 14).contains("Cut:"), "la coupe se dit");
    // Ce qui est coupé se recolle ailleurs.
    press(&mut app, "$p");
    assert_eq!(app.sheet().unwrap().line().unwrap(), format!("{kept}{}", &line[..3]));
    press(&mut app, "uu");
    assert_eq!(text(&app), before);

    // `V` prend les lignes entières : deux lignes copiées, puis collées en bas.
    press(&mut app, "V");
    assert!(screen(&mut app, 100, 14).contains("V-LINE"));
    press(&mut app, "jy");
    assert!(app.pick.is_none(), "copier referme la sélection");
    press(&mut app, "Gp");
    let after = text(&app);
    assert_eq!(after.lines().count(), before.lines().count() + 2, "{after}");
    // Le curseur était sur le conflit, deuxième ligne : ce sont elle et la suivante.
    let taken = before.lines().skip(1).take(2).collect::<Vec<_>>().join("\n");
    assert!(after.ends_with(&format!("{taken}\n")), "{after}");
}

/// Une sélection ne survit ni à l'insertion, ni au changement de fichier.
#[test]
fn a_selection_does_not_outlive_its_moment() {
    let dir = make_conflict("pick-gone", &[]);
    let mut app = open(&dir);
    press(&mut app, "v");
    press(&mut app, "i");
    assert!(app.pick.is_none(), "se mettre à écrire abandonne la sélection");
    key(&mut app, KeyCode::Esc);
    press(&mut app, "V");
    key(&mut app, KeyCode::Tab);
    assert!(app.pick.is_none(), "changer de fichier aussi");
}

/// `Ctrl+V` colle dans une saisie : une seule ligne, celle du registre.
#[test]
fn pasting_into_a_prompt() {
    let dir = make_conflict("prompt-paste", &[]);
    let mut app = open(&dir);
    press(&mut app, ">");
    press(&mut app, "yy");
    let line = app.sheet().unwrap().line().unwrap().to_string();
    press(&mut app, "/");
    ctrl(&mut app, 'v');
    let shown = screen(&mut app, 100, 14);
    assert!(shown.contains(&format!("find: {line}")), "{shown}");
}

/// Pendant que le modèle travaille, le bloc est à lui : le résultat ne se
/// modifie plus, et l'écran le dit autrement que par la seule ligne d'état.
#[test]
fn the_result_is_read_only_while_the_model_works() {
    let dir = make_conflict("locked", &[]);
    let mut app = open(&dir);
    let seg = app.sheet().unwrap().pos().seg;
    let before = text(&app);
    app.waiting_on(seg);

    // Tout ce qui écrirait est refusé, et dit pourquoi.
    for keys in ["i", ">", "<", "m", "dd", "x", "p", "u", " "] {
        press(&mut app, keys);
        assert_eq!(text(&app), before, "{keys} ne doit rien changer");
        assert_eq!(app.mode, Mode::Normal, "{keys} ne doit pas ouvrir l'insertion");
    }
    ctrl(&mut app, 's');
    assert!(!app.sheet().unwrap().staged, "Ctrl+S n'écrit pas non plus");
    let shown = screen(&mut app, 100, 14);
    assert!(shown.contains("The model is working on this block"), "{shown}");

    // Lire, chercher et copier restent possibles.
    press(&mut app, "j");
    press(&mut app, "yy");
    assert!(app.clipboard.taken().is_some(), "copier reste permis");
    press(&mut app, "/");
    assert!(app.prompt.is_some(), "chercher aussi");
    key(&mut app, KeyCode::Esc);

    // Le bloc porte le sablier, et le reste du fichier non.
    let shown = screen(&mut app, 100, 14);
    // L'écran de test est en mode sobre : le sablier y est fait de caractères
    // que tout terminal connaît.
    let turning = shown.lines().filter(|line| ['|', '/', '-', '\\'].iter().any(|frame| line.contains(&format!("{frame}│"))));
    assert_eq!(turning.count(), 1, "une seule ligne porte le sablier : {shown}");

    // Échap rend la main.
    key(&mut app, KeyCode::Esc);
    assert!(app.pending.is_none(), "Échap renonce à la demande");
    press(&mut app, "n");
    press(&mut app, ">");
    assert_ne!(text(&app), before, "le résultat se modifie de nouveau");
}

/// Un fichier à deux conflits, ouvert, et les blocs de ces conflits.
fn two_conflicts(name: &str) -> (App, Vec<usize>) {
    let base = "a\nb\nc\nd\ne\nf\ng\nh\ni\n";
    let ours = "a\nB ours\nc\nd\ne\nf\ng\nH ours\ni\n";
    let theirs = "a\nB theirs\nc\nd\ne\nf\ng\nH theirs\ni\n";
    let dir = make_conflict(name, &[("pair.txt", base, Some(ours), Some(theirs))]);
    let mut app = open(&dir);
    while !app.file().is_some_and(|file| file.entry.path.ends_with("pair.txt")) {
        app.apply(Action::File(1));
    }
    let doc = &app.sheet().unwrap().doc;
    let segs: Vec<usize> = (0..doc.segs.len()).filter(|seg| doc.segs[*seg].kind == Kind::Conflict).collect();
    assert_eq!(segs.len(), 2, "deux conflits distincts");
    (app, segs)
}

fn proposal_for(block: usize, line: &str) -> Proposal {
    Proposal { block, lines: vec![line.to_string()], why: format!("why {line}"), ..Proposal::default() }
}

/// Plusieurs propositions s'examinent l'une après l'autre : chacune se garde ou
/// se refuse sans toucher aux autres, et l'examen entier se défait.
#[test]
fn several_proposals_are_judged_one_by_one() {
    let (mut app, segs) = two_conflicts("several");
    let file = app.current;
    let before = text(&app);
    // Dans le désordre : chaque proposition retrouve son bloc par son rang.
    app.open_review(file, &segs, vec![proposal_for(1, "H both"), proposal_for(0, "B both")]);
    let shown = screen(&mut app, 120, 16);
    assert!(text(&app).contains("B both") && text(&app).contains("H both"), "{}", text(&app));
    assert!(shown.contains("block 1/2 · proposal"), "{shown}");
    assert!(shown.contains("n N others") && shown.contains("Alt+Enter keeps all"), "{shown}");
    assert_eq!(colour_of(&mut app, "B both"), Some(Color::Indexed(54)));
    assert_eq!(colour_of(&mut app, "H both"), Some(Color::Indexed(54)));
    assert_eq!(app.sheet().unwrap().line(), Some("B both"), "le curseur est sur la première");

    // Rien ne s'écrit tant qu'on n'a pas tranché : une retouche se perdrait.
    let reviewed = text(&app);
    press(&mut app, "x");
    assert_eq!(text(&app), reviewed);
    assert!(screen(&mut app, 120, 16).contains("Decide on the proposal first"));

    // `n` et `N` vont de l'une à l'autre, le curseur avec.
    press(&mut app, "n");
    assert!(screen(&mut app, 120, 16).contains("block 2/2"));
    assert_eq!(app.sheet().unwrap().line(), Some("H both"));
    press(&mut app, "N");
    assert!(screen(&mut app, 120, 16).contains("block 1/2"));

    // Garder la première passe à la seconde, qui seule reste en violet.
    key(&mut app, KeyCode::Enter);
    let shown = screen(&mut app, 120, 16);
    assert!(shown.contains("block 2/2") && shown.contains("here is the next one"), "{shown}");
    assert_ne!(colour_of(&mut app, "B both"), Some(Color::Indexed(54)));
    assert_eq!(colour_of(&mut app, "H both"), Some(Color::Indexed(54)));

    // Refuser la seconde rend son bloc au conflit, sans toucher à la première.
    key(&mut app, KeyCode::Esc);
    assert!(app.review.is_none(), "tout est jugé : l'examen se referme");
    assert!(text(&app).contains("B both") && !text(&app).contains("H both"), "{}", text(&app));
    assert_eq!(app.sheet().unwrap().doc.unresolved(), 1);
    assert!(screen(&mut app, 120, 16).contains("1 kept, 1 refused"));

    // `u` ramène la proposition refusée, puis défait l'examen entier.
    press(&mut app, "u");
    assert!(text(&app).contains("H both"));
    press(&mut app, "u");
    assert_eq!(text(&app), before);
}

/// `Alt+Entrée` garde tout ce qui attend ; redemander refuse tout d'abord.
#[test]
fn keeping_or_refusing_every_proposal_at_once() {
    let (mut app, segs) = two_conflicts("at-once");
    let file = app.current;
    let before = text(&app);
    let both = || vec![proposal_for(0, "B both"), proposal_for(1, "H both")];

    app.open_review(file, &segs, both());
    assert!(app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)));
    assert!(app.review.is_none());
    assert_eq!(app.sheet().unwrap().doc.unresolved(), 0);
    assert!(screen(&mut app, 120, 16).contains("2 proposals kept"));
    press(&mut app, "u");
    assert_eq!(text(&app), before, "un seul pas défait les deux");

    // `Alt+M` sur un examen en cours : tout est refusé, puis la demande repart
    // — et bute ici sur l'absence de modèle, ce qui suffit à le voir.
    app.open_review(file, &segs, both());
    alt(&mut app, 'm');
    assert!(app.review.is_none());
    assert_eq!(text(&app), before);
    assert!(screen(&mut app, 120, 16).contains("no model configured"));

    // Une réponse incomplète se dit, et s'examine pour ce qu'elle a.
    app.open_review(file, &segs, vec![proposal_for(1, "H both")]);
    let shown = screen(&mut app, 120, 16);
    assert!(shown.contains("1 of 2 conflicts got a proposal"), "{shown}");
    assert!(text(&app).contains("H both") && !text(&app).contains("B both"));
}

/// Une sélection désigne plusieurs blocs : `>`, `<` et `Espace` valent alors
/// pour chacun, en un seul pas, et `Alt+M` ne demande que ceux-là.
#[test]
fn a_selection_names_several_blocks() {
    let (mut app, _) = two_conflicts("named");
    let before = text(&app);

    press(&mut app, "gVG");
    press(&mut app, ">");
    assert!(text(&app).contains("B ours") && text(&app).contains("H ours"), "{}", text(&app));
    assert_eq!(app.sheet().unwrap().doc.unresolved(), 0);
    assert!(app.pick.is_none(), "la sélection a servi");
    assert!(screen(&mut app, 120, 16).contains("Took ours in 2 blocks"));
    press(&mut app, "u");
    assert_eq!(text(&app), before, "un seul pas à défaire");

    // Une sélection qui ne couvre que le second conflit ne prend que lui.
    press(&mut app, "GV");
    press(&mut app, "kk<");
    assert!(text(&app).contains("H theirs") && !text(&app).contains("B theirs"), "{}", text(&app));
    assert_eq!(app.sheet().unwrap().doc.unresolved(), 1);
    press(&mut app, "u");

    // `Espace` tient pour réglés ceux de la sélection.
    press(&mut app, "gVG");
    press(&mut app, " ");
    assert_eq!(app.sheet().unwrap().doc.unresolved(), 0);
    assert!(screen(&mut app, 120, 16).contains("Kept 2 results as they are"));
    press(&mut app, "u");
    assert_eq!(app.sheet().unwrap().doc.unresolved(), 2);

    // `Alt+M` sur une sélection sans conflit le dit ; `Alt+Maj+M` prend tout le
    // fichier et va jusqu'à la demande — qui bute ici sur l'absence de modèle.
    press(&mut app, "gV");
    alt(&mut app, 'm');
    assert!(screen(&mut app, 120, 16).contains("No pending conflict in the selection"));
    key(&mut app, KeyCode::Esc);
    alt(&mut app, 'M');
    assert!(screen(&mut app, 120, 16).contains("no model configured"));
    // Sans conflit à régler, tout le fichier n'a rien à demander.
    press(&mut app, "gVG");
    press(&mut app, ">");
    alt(&mut app, 'M');
    assert!(screen(&mut app, 120, 16).contains("No conflict left to resolve in this file"));
}

/// `Alt+R` ouvre le journal du modèle : ce qu'il se dit pendant qu'il travaille,
/// puis ce qui s'est passé une fois la demande finie ou abandonnée.
#[test]
fn the_reasoning_of_the_model_can_be_read() {
    use crate::ai::Entry;
    let dir = make_conflict("trace", &[]);
    let mut app = open(&dir);

    // Sans demande, il n'y a rien à lire, et c'est dit.
    let mut idle = open(&dir);
    alt(&mut idle, 'r');
    assert!(idle.trace.is_none());
    assert!(screen(&mut idle, 100, 14).contains("No request to the model yet"));

    let seg = app.sheet().unwrap().pos().seg;
    let before = text(&app);
    app.waiting_on(seg);
    assert!(screen(&mut app, 110, 14).contains("Alt+R its reasoning"), "la ligne d'état dit où regarder");
    alt(&mut app, 'r');
    let shown = screen(&mut app, 100, 20);
    assert!(shown.contains("The model at work · lmstudio/petit"), "{shown}");
    assert!(shown.contains("Waiting for the first words of the model"), "{shown}");

    // Le journal se remplit sous les yeux.
    let journal = &mut app.pending.as_mut().unwrap().ask.journal;
    journal.push(Entry::Round(1));
    journal.push(Entry::Thinking("Les deux côtés renomment la même ".to_string()));
    journal.push(Entry::Thinking("fonction.".to_string()));
    journal.push(Entry::Tool { what: "grep beta".to_string(), got: "deux.txt:1:beta".to_string() });
    journal.push(Entry::Spent { input: 812, output: 64, stop: "calls tools".to_string() });
    let shown = screen(&mut app, 100, 20);
    for part in ["Round 1", "| Les deux côtés renomment la même fonction.", "-> grep beta", "deux.txt:1:beta", "812 tokens in · 64 out · calls tools"] {
        assert!(shown.contains(part), "« {part} » manque : {shown}");
    }

    // Le journal ouvert, les touches sont à lui : rien ne s'édite, et Échap le
    // referme sans renoncer à la demande.
    press(&mut app, "jkgG ");
    assert_eq!(text(&app), before);
    key(&mut app, KeyCode::Esc);
    assert!(app.trace.is_none() && app.pending.is_some(), "Échap ferme le journal, pas la demande");

    // Abandonnée, la demande laisse son journal, et sa fin dit pourquoi.
    key(&mut app, KeyCode::Esc);
    assert!(app.pending.is_none());
    alt(&mut app, 'r');
    let shown = screen(&mut app, 100, 20);
    assert!(shown.contains("The last request · lmstudio/petit"), "{shown}");
    assert!(shown.contains("Round 1") && shown.contains("End: given up"), "{shown}");
    alt(&mut app, 'r');
    assert!(app.trace.is_none(), "Alt+R le referme aussi");
}

/// Un long journal suit sa fin tant qu'on ne remonte pas, et ne remonte pas
/// au-delà de son début.
#[test]
fn a_long_journal_follows_its_end() {
    use crate::ai::Entry;
    let dir = make_conflict("trace-long", &[]);
    let mut app = open(&dir);
    let seg = app.sheet().unwrap().pos().seg;
    app.waiting_on(seg);
    let journal = &mut app.pending.as_mut().unwrap().ask.journal;
    for round in 1..=30 {
        journal.push(Entry::Round(round));
        journal.push(Entry::Said(format!("réponse {round}")));
    }
    alt(&mut app, 'r');
    let shown = screen(&mut app, 100, 16);
    assert!(shown.contains("réponse 30") && !shown.contains("Round 1 "), "la fin d'abord : {shown}");

    press(&mut app, "g");
    let shown = screen(&mut app, 100, 16);
    assert!(shown.contains("Round 1 ") && !shown.contains("réponse 30"), "g remonte au début : {shown}");
    assert!(shown.contains("G follows the end"), "{shown}");
    let top = app.trace.unwrap().back;
    press(&mut app, "k");
    screen(&mut app, 100, 16);
    assert_eq!(app.trace.unwrap().back, top, "pas plus haut que le début");

    // Revenu en bas, ce qui arrive se voit de nouveau.
    press(&mut app, "G");
    app.pending.as_mut().unwrap().ask.journal.push(Entry::Said("la dernière".to_string()));
    assert!(screen(&mut app, 100, 16).contains("la dernière"));
}

/// Une demande qui échoue le dit, garde son journal, et rend le bloc : la
/// raison de l'arrêt se lit en entier dans le journal.
#[test]
fn a_failed_request_tells_why() {
    use crate::ai::{Entry, Step};
    let dir = make_conflict("trace-failed", &[]);
    let mut app = open(&dir);
    let seg = app.sheet().unwrap().pos().seg;
    let to = app.fed_on(seg);
    let why = "the answer was cut at the token limit after 32768 tokens, all of them spent thinking: raise limit.output, or make the model think less";
    for step in [
        Step::Log(Entry::Round(1)),
        Step::Doing("thinking".to_string()),
        Step::Log(Entry::Thinking("Je pèse, je pèse…".to_string())),
        Step::Log(Entry::Spent { input: 812, output: 32768, stop: "cut at the token limit".to_string() }),
        Step::Log(Entry::Ended(why.to_string())),
        Step::Done(Err(why.to_string())),
    ] {
        to.send(step).unwrap();
    }
    assert!(app.tick(), "la fin de la demande se dessine");
    assert!(app.pending.is_none() && app.review.is_none());
    // Même sur un écran étroit, on sait qu'il s'est arrêté et où lire pourquoi.
    let shown = screen(&mut app, 80, 20);
    assert!(shown.contains("The model stopped · Alt+R tells more · the answer was cut at the token limit"), "{shown}");

    alt(&mut app, 'r');
    let shown = screen(&mut app, 80, 24);
    // Le texte du panneau, ses lignes repliées remises bout à bout.
    let inside = |line: &str| line.split('│').nth(1).map(|text| text.trim().to_string());
    let flat: String = shown.lines().filter_map(inside).collect::<Vec<_>>().join(" ");
    assert!(shown.contains("The last request · lmstudio/petit"), "{shown}");
    for part in ["| Je pèse, je pèse…", "812 tokens in · 32768 out · cut at the token limit", "raise limit.output, or make the model think less"] {
        assert!(flat.contains(part), "« {part} » manque : {shown}");
    }
    // Le bloc est rendu : on peut résoudre à la main, ou redemander.
    key(&mut app, KeyCode::Esc);
    let before = text(&app);
    press(&mut app, ">");
    assert_ne!(text(&app), before);
}

/// `y` attend son objet, comme dans `gitlog` : `yy` la ligne, `y>` et `y<` un
/// côté du bloc, `yf` `yn` `yp` le fichier. Copier ne change rien au résultat.
#[test]
fn y_names_what_it_copies() {
    let dir = make_conflict("yank-what", &[]);
    let mut app = open(&dir);
    let before = text(&app);
    let (ours, theirs) = {
        let sheet = app.sheet().unwrap();
        let segment = &sheet.doc.segs[sheet.pos().seg];
        (sheet.doc.ours[segment.left.clone()].join("\n"), sheet.doc.theirs[segment.right.clone()].join("\n"))
    };
    assert_ne!(ours, theirs);

    // Le menu se montre tant que `y` attend sa suite.
    press(&mut app, "y");
    let menu = screen(&mut app, 100, 16);
    for part in ["─ Copy ─", "y   this line", ">   ours, for this block", "<   theirs, for this block", "f   file path", "p   full path, on the disk"] {
        assert!(menu.contains(part), "« {part} » manque : {menu}");
    }
    press(&mut app, ">");
    assert!(!screen(&mut app, 100, 16).contains("─ Copy ─"), "le menu se referme");
    assert_eq!(app.clipboard.taken(), Some(ours.clone()));
    press(&mut app, "y<");
    assert_eq!(app.clipboard.taken(), Some(theirs.clone()));
    assert_eq!(text(&app), before, "copier ne prend aucun côté");

    // Des lignes entières : `p` les rend sous le curseur.
    press(&mut app, "p");
    assert!(text(&app).contains(&theirs));
    press(&mut app, "u");
    assert_eq!(text(&app), before);

    // Le fichier, avec les lettres de `gitlog`.
    let path = app.file().unwrap().entry.path.clone();
    press(&mut app, "yf");
    assert_eq!(app.clipboard.taken(), Some(path.clone()));
    press(&mut app, "yp");
    assert_eq!(app.clipboard.taken().map(PathBuf::from), Some(app.repo.root.join(&path)));
    // Une touche qui ne nomme rien annule, et n'agit pas pour son compte.
    press(&mut app, "yj");
    assert_eq!(app.clipboard.taken().map(PathBuf::from), Some(app.repo.root.join(&path)));
    press(&mut app, "y");
    key(&mut app, KeyCode::Esc);
    assert!(app.keys.pending().is_none());

    // Hors d'un changement, il n'y a pas de côté à copier.
    press(&mut app, "gy>");
    assert!(app.flash().is_some_and(|said| said.contains("No lines on that side")), "{:?}", app.flash());

    // Pendant que le modèle travaille, copier un côté reste permis.
    press(&mut app, "n");
    let seg = app.sheet().unwrap().pos().seg;
    app.waiting_on(seg);
    press(&mut app, "yy");
    press(&mut app, "y>");
    assert_eq!(app.clipboard.taken(), Some(ours));
}

/// Une fusion arrêtée sur un conflit dont chaque côté a une histoire : deux
/// commits de chaque côté touchent `a.txt`, un seul le bloc en conflit.
fn make_history(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gitmerge-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let commit = |text: &str, message: &str| {
        std::fs::write(dir.join("a.txt"), text).unwrap();
        assert!(git(&dir, &["add", "-A"]) && git(&dir, &["commit", "-q", "-m", message]), "{message}");
    };
    assert!(git(&dir, &["init", "-q", "-b", "main"]));
    commit(BASE, "Base");
    assert!(git(&dir, &["checkout", "-q", "-b", "feature"]));
    commit(&BASE.replace("two", "TWO theirs"), "feat: theirs shout the second line\n\nThe readers at the back asked for it.");
    commit(&BASE.replace("two", "TWO theirs").replace("eight", "eight\nnine"), "feat: theirs add a ninth line");
    assert!(git(&dir, &["checkout", "-q", "main"]));
    commit(&BASE.replace("six", "SIX"), "fix: ours raise the sixth line");
    commit(&BASE.replace("six", "SIX").replace("two", "TWO ours"), "feat: ours shout the second line");
    assert!(!git(&dir, &["merge", "feature"]), "la fusion doit s'arrêter sur un conflit");
    dir
}

/// Attend que l'historique soit lu.
fn wait_history(app: &mut App) {
    let limit = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while app.history.as_ref().is_some_and(|history| history.loading()) {
        app.tick();
        assert!(std::time::Instant::now() < limit, "git ne répond pas");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// `L` : ce que chaque côté a fait du bloc en conflit depuis l'ancêtre commun,
/// puis du fichier entier avec `Tab`. Le panneau se lit sans rien déplacer.
#[test]
fn the_history_of_a_conflict_shows_both_sides() {
    let dir = make_history("history");
    let mut app = open(&dir);
    press(&mut app, "n");
    let (before, row) = (text(&app), app.sheet().unwrap().row);
    press(&mut app, "L");
    assert!(app.busy(), "la lecture de git tient l'écran en éveil");
    wait_history(&mut app);
    let subjects = |app: &App| -> Vec<Vec<String>> {
        let sections = app.history.as_ref().unwrap().sections().unwrap();
        sections.iter().map(|section| section.commits.iter().map(|commit| commit.subject().to_string()).collect()).collect()
    };
    // Le bloc : un commit de chaque côté, ceux qui ont écrit ces lignes.
    assert_eq!(subjects(&app), [vec!["feat: ours shout the second line"], vec!["feat: theirs shout the second line"]]);
    let shown = screen(&mut app, 120, 20);
    for part in ["─ History · a.txt · this block ─", "Ours · main · 1 commit", "Theirs · feature · 1 commit", "-two", "+TWO ours", "Enter widens"] {
        assert!(shown.contains(part), "« {part} » manque :\n{shown}");
    }

    // Les touches sont au panneau : le curseur et le résultat ne bougent pas.
    press(&mut app, "j");
    let shown = screen(&mut app, 120, 20);
    assert!(shown.contains("The readers at the back asked for it.") && shown.contains("+TWO theirs"), "{shown}");
    press(&mut app, ">ddx");
    assert_eq!((text(&app), app.sheet().unwrap().row), (before.clone(), row));
    // `y` y copie, avec les lettres de gitlog.
    press(&mut app, "ys");
    assert_eq!(app.clipboard.taken().as_deref(), Some("feat: theirs shout the second line"));

    // `Tab` élargit au fichier : tout ce que chaque côté en a fait.
    key(&mut app, KeyCode::Tab);
    wait_history(&mut app);
    assert_eq!(
        subjects(&app),
        [
            vec!["feat: ours shout the second line", "fix: ours raise the sixth line"],
            vec!["feat: theirs add a ninth line", "feat: theirs shout the second line"]
        ]
    );
    assert!(screen(&mut app, 120, 20).contains("─ History · a.txt · the file ─"));
    // La molette fait défiler le détail, un clic choisit un commit.
    use ratatui::crossterm::event::{MouseEvent, MouseEventKind};
    let wheel = MouseEvent { kind: MouseEventKind::ScrollDown, column: 60, row: 8, modifiers: KeyModifiers::NONE };
    assert!(matches!(crate::merge::keys::on_mouse(&app, wheel), Some(Action::HistoryScroll(delta)) if delta > 0));
    // `Échap` referme, et l'on retrouve sa place.
    key(&mut app, KeyCode::Esc);
    assert!(app.history.is_none());
    assert_eq!((text(&app), app.sheet().unwrap().row), (before, row));

    // Hors d'un changement : l'historique du fichier, sans portée entre quoi passer.
    press(&mut app, "ggL");
    wait_history(&mut app);
    let history = app.history.as_ref().unwrap();
    assert!(!history.has_block());
    assert_eq!(subjects(&app)[0].len(), 2);
    let shown = screen(&mut app, 120, 20);
    assert!(shown.contains("─ History · a.txt ─") && !shown.contains("Tab file / block"), "{shown}");
    press(&mut app, "L");
    assert!(app.history.is_none(), "L le referme aussi");

    // Un bloc que seul leur côté a changé : le nôtre n'en a aucune ligne.
    press(&mut app, "GL");
    wait_history(&mut app);
    let sections = app.history.as_ref().unwrap().sections().unwrap();
    assert_eq!(sections[1].commits.iter().map(|commit| commit.subject()).collect::<Vec<_>>(), ["feat: theirs add a ninth line"]);
    assert!(sections[0].note.as_deref().is_some_and(|note| note.starts_with("No line of the block on this side")), "{:?}", sections[0].note);
    // Pendant que le modèle travaille, lire l'historique reste permis.
    key(&mut app, KeyCode::Esc);
    let seg = app.sheet().unwrap().pos().seg;
    app.waiting_on(seg);
    press(&mut app, "L");
    assert!(app.history.is_some());
}

const ROUTE_BASE: &str = "function route(q, idx) {\n  if (idx === \"data\") {\n    sort = [\"name\"];\n  }\n}\n";
const ROUTE_OURS: &str = "function route(q, idx) {\n  sort = getDefaultSort(idx);\n}\n";
const ROUTE_THEIRS: &str = "function route(q, idx) {\n  if (idx === \"data\" || !idx) {\n    sort = [\"rank\", \"name\"];\n  }\n}\n";
const SORT_OURS: &str = "export function getDefaultSort(idx) {\n  if (idx === \"data\") {\n    return [\"name\"];\n  }\n}\n";
const SORT_PORTED: &str = "export function getDefaultSort(idx) {\n  if (idx === \"data\" || !idx) {\n    return [\"rank\", \"name\"];\n  }\n}\n";

/// Du code qui a changé de fichier : `main` a sorti le tri de `route.ts` dans
/// `sort.ts`, que `feature` a changé sur place. Le conflit est dans `route.ts` ;
/// ce que `feature` voulait doit se reporter dans `sort.ts`, que la fusion
/// n'arrête pas. `notes.txt` est fusionné par git, sans conflit. Le dépôt, et
/// l'outil ouvert sur `route.ts`.
fn moved_code(name: &str) -> (PathBuf, App) {
    let dir = make_conflict(
        name,
        &[
            ("lib/route.ts", ROUTE_BASE, Some(ROUTE_OURS), Some(ROUTE_THEIRS)),
            ("lib/sort.ts", "", Some(SORT_OURS), Some("")),
            ("notes.txt", "un\n", Some("un\n"), Some("un\ndeux\n")),
        ],
    );
    let mut app = open(&dir);
    while !app.file().is_some_and(|file| file.entry.path == "lib/route.ts") {
        app.apply(Action::File(1));
    }
    (dir, app)
}

/// `f` ouvre un fichier que la fusion n'arrête pas, à côté des conflits : sur
/// deux colonnes, la version de HEAD et le fichier, qu'on édite comme un
/// résultat. C'est de quoi reporter à la main ce qu'un conflit demande ailleurs.
#[test]
fn a_file_opens_beside_the_conflicts() {
    let (dir, mut app) = moved_code("beside");
    let route = app.current;

    // `f` : la liste suit la saisie, le nom du fichier d'abord.
    press(&mut app, "f");
    let shown = screen(&mut app, 120, 20);
    assert!(shown.contains("Open a file beside the conflicts") && shown.contains("open:"), "{shown}");
    assert!(shown.contains("a.txt") && shown.contains("lib/sort.ts") && shown.contains("notes.txt"), "{shown}");
    press(&mut app, "zzz");
    let shown = screen(&mut app, 120, 20);
    assert!(shown.contains("no file matches") && shown.contains("no file ·"), "{shown}");
    for _ in 0..3 {
        key(&mut app, KeyCode::Backspace);
    }
    press(&mut app, "SORT");
    let shown = screen(&mut app, 120, 20);
    assert!(shown.contains("lib/sort.ts") && shown.contains("1 file ·") && !shown.contains("notes.txt"), "{shown}");
    key(&mut app, KeyCode::Enter);
    assert!(app.prompt.is_none() && app.picker.is_none());
    assert!(app.beside() && app.file().unwrap().entry.path == "lib/sort.ts");
    assert_eq!(text(&app), SORT_OURS);

    // Deux colonnes : la nôtre et le fichier. Rien à droite, rien qui attende.
    let shown = screen(&mut app, 120, 20);
    assert!(shown.contains("ours · main") && shown.contains("file · lib/sort.ts") && shown.contains("beside the conflicts"), "{shown}");
    assert!(!shown.contains("theirs") && shown.contains(&format!("file {}/{}", app.current + 1, app.files.len())), "{shown}");
    assert_eq!(shown.lines().nth(3).unwrap().matches('│').count(), 1, "un seul filet : {shown}");
    assert!(!app.file().unwrap().staged() && app.file().unwrap().settled(), "il n'attend rien tant qu'on n'y touche pas");

    // On y écrit comme dans un résultat : la retouche se voit, face à ce qu'elle remplace.
    press(&mut app, "j");
    press(&mut app, "A");
    press(&mut app, " // ported");
    key(&mut app, KeyCode::Esc);
    assert!(text(&app).contains("if (idx === \"data\") { // ported\n"), "{}", text(&app));
    let shown = screen(&mut app, 120, 20);
    assert!(shown.contains("not saved") && shown.contains("edited by hand") && shown.contains("> puts ours back"), "{shown}");
    assert!(!app.file().unwrap().settled(), "retouché, il attend d'être remis à git");
    // `>` remet nos lignes, `u` revient à la retouche.
    press(&mut app, ">");
    assert_eq!(text(&app), SORT_OURS);
    press(&mut app, "u");
    assert!(text(&app).contains("// ported"));
    check(&app.sheet().unwrap().doc);

    // `Maj+Tab` retourne aux conflits ; `f` sur un fichier déjà ouvert y revient.
    key(&mut app, KeyCode::BackTab);
    assert!(!app.beside());
    app.open_beside("lib/sort.ts");
    assert!(app.beside() && text(&app).contains("// ported"), "le même document, pas un autre");
    let files = app.files.len();
    assert!(app.open_beside("lib/route.ts") && app.current == route && app.files.len() == files, "un conflit ne s'ouvre pas deux fois");

    // `S` sur le conflit mène au fichier retouché : il reste à remettre à git.
    press(&mut app, ">S");
    assert_eq!(app.flash(), Some("Staged lib/route.ts · 3 files left"));
    while !app.beside() {
        app.apply(Action::File(1));
    }
    assert_eq!(std::fs::read_to_string(dir.join("lib/sort.ts")).unwrap(), SORT_OURS, "rien n'est écrit avant qu'on le demande");
    press(&mut app, "S");
    assert!(std::fs::read_to_string(dir.join("lib/sort.ts")).unwrap().contains("// ported"));
    assert!(git_out(&dir, &["diff", "--cached", "--name-only", "HEAD"]).contains("lib/sort.ts"));
    assert!(app.files.iter().find(|file| file.beside).unwrap().settled());
    let _ = std::fs::remove_dir_all(dir);
}

/// Un fichier que git a fusionné seul s'ouvre tel qu'il est sur le disque : ce
/// que la fusion y apporte est déjà pris, et le fichier n'attend rien. Il ne
/// retient pas la conclusion, et `R` le garde ouvert.
#[test]
fn a_file_merged_by_git_opens_as_it_is() {
    let (dir, mut app) = moved_code("beside-merged");
    assert!(app.open_beside("notes.txt"));
    assert_eq!(text(&app), "un\ndeux\n");
    let doc = &app.sheet().unwrap().doc;
    assert_eq!(doc.segs.iter().map(|seg| seg.kind).collect::<Vec<_>>(), [Kind::Equal, Kind::Right]);
    assert_eq!(app.sheet().unwrap().row, 0, "il s'ouvre en haut");
    press(&mut app, "}");
    let shown = screen(&mut app, 120, 20);
    assert!(shown.contains("differs from ours") && shown.contains("> puts ours back"), "{shown}");
    // `>` remet notre version de ces lignes ; `<`, le fichier du disque.
    press(&mut app, ">");
    assert_eq!(text(&app), "un\n");
    press(&mut app, "<");
    assert_eq!(text(&app), "un\ndeux\n");
    press(&mut app, "uu");
    assert!(!app.sheet().unwrap().dirty || text(&app) == "un\ndeux\n");

    // Ce qui ne s'ouvre pas le dit, et n'entre pas dans la liste.
    let files = app.files.len();
    assert!(!app.open_beside("nowhere.txt") && !app.open_beside("../outside.txt"));
    assert_eq!(app.files.len(), files);
    assert!(app.flash().unwrap().contains("does not open here"), "{:?}", app.flash());

    // `R` relit les conflits et garde le fichier ouvert à côté.
    press(&mut app, "R");
    key(&mut app, KeyCode::Char('y'));
    assert!(app.files.iter().any(|file| file.beside && file.entry.path == "notes.txt"));
    assert_eq!(app.files.iter().filter(|file| !file.beside).count(), 3);
    let _ = std::fs::remove_dir_all(dir);
}

/// Des touches au hasard dans un fichier ouvert à côté : le document reste
/// sain, à toute taille d'écran, liste des fichiers comprise.
#[test]
fn any_keys_keep_a_file_beside_sound() {
    let (dir, mut app) = moved_code("beside-fuzz");
    let keys = [
        KeyCode::Char('j'), KeyCode::Char('k'), KeyCode::Char('>'), KeyCode::Char('<'), KeyCode::Char('x'), KeyCode::Char('i'),
        KeyCode::Char('a'), KeyCode::Char('o'), KeyCode::Char('O'), KeyCode::Char('d'), KeyCode::Char('u'), KeyCode::Char('A'),
        KeyCode::Char(' '), KeyCode::Char('}'), KeyCode::Char('{'), KeyCode::Char('G'), KeyCode::Char('g'), KeyCode::Char('w'),
        KeyCode::Char('n'), KeyCode::Char('l'), KeyCode::Char('h'), KeyCode::Char('$'), KeyCode::Char('z'), KeyCode::Char('f'),
        KeyCode::Char('m'), KeyCode::Char('M'), KeyCode::Char('p'), KeyCode::Char('V'), KeyCode::Char('y'),
        KeyCode::Esc, KeyCode::Enter, KeyCode::Backspace, KeyCode::Delete, KeyCode::Up, KeyCode::Down, KeyCode::Left,
        KeyCode::Right, KeyCode::PageDown, KeyCode::PageUp, KeyCode::Esc, KeyCode::Backspace,
    ];
    let mut seed = 7u32;
    let mut next = move |below: usize| {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
        (seed >> 16) as usize % below
    };
    for path in ["lib/sort.ts", "notes.txt"] {
        assert!(app.open_beside(path));
        for step in 0..600 {
            key(&mut app, keys[next(keys.len())]);
            if let Some(sheet) = app.sheet() {
                check(&sheet.doc);
                assert!(sheet.row < sheet.doc.rows().max(1), "{path}, pas {step}");
            }
            if step % 5 == 0 {
                screen(&mut app, 40 + next(120) as u16, 8 + next(40) as u16);
            }
        }
        key(&mut app, KeyCode::Esc);
        key(&mut app, KeyCode::Esc);
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Ce que le modèle propose pour le conflit de `route.ts` : garder l'appel, et
/// reporter le tri de `feature` dans `sort.ts`, où le code est parti.
fn moved_proposal() -> Proposal {
    let lines = |words: &[&str]| words.iter().map(|word| word.to_string()).collect::<Vec<_>>();
    Proposal {
        lines: lines(&["  sort = getDefaultSort(idx);"]),
        why: "Ours moved the sort to lib/sort.ts; theirs changed it in place.".to_string(),
        elsewhere: vec![Elsewhere {
            path: "lib/sort.ts".to_string(),
            old: lines(&["  if (idx === \"data\") {", "    return [\"name\"];"]),
            new: lines(&["  if (idx === \"data\" || !idx) {", "    return [\"rank\", \"name\"];"]),
            why: "theirs sorts by rank, and when no index is given".to_string(),
        }],
        ..Proposal::default()
    }
}

/// Le texte d'un fichier ouvert dans l'outil, où qu'on soit.
fn text_of(app: &App, path: &str) -> String {
    app.files.iter().find(|file| file.entry.path == path).and_then(|file| file.sheet()).expect("le fichier est ouvert").doc.text()
}

/// Une proposition qui demande une modification dans un autre fichier : elle
/// se juge en deux temps, le bloc puis la modification, chacune dans son
/// fichier ; rien ne s'écrit avant qu'on le demande, et `S` y mène.
#[test]
fn a_proposal_carries_its_change_elsewhere() {
    let (dir, mut app) = moved_code("elsewhere");
    let route = app.current;
    let seg = app.sheet().unwrap().pos().seg;
    app.open_review(route, &[seg], vec![moved_proposal()]);

    // Le bloc d'abord, dans son fichier ; la ligne d'état dit ce qui le suit.
    assert_eq!(app.current, route);
    let shown = screen(&mut app, 140, 16);
    assert!(shown.contains("block 1/1 · proposal · +1 elsewhere"), "{shown}");
    assert!(shown.contains("n N others") && shown.contains("Alt+Enter keeps all"), "{shown}");
    // Le fichier d'à côté est ouvert, la modification y est déjà — en mémoire seulement.
    assert_eq!(text_of(&app, "lib/sort.ts"), SORT_PORTED);
    assert_eq!(std::fs::read_to_string(dir.join("lib/sort.ts")).unwrap(), SORT_OURS);
    // `e` la nomme, avec sa taille et sa raison.
    press(&mut app, "e");
    let panel = screen(&mut app, 140, 20);
    assert!(panel.contains("Elsewhere") && panel.contains("lib/sort.ts +2 −2 · to judge") && panel.contains("theirs sorts by rank"), "{panel}");
    press(&mut app, "e");
    // Au-dessus du code, où mènent les flèches : la suite est à droite. On y
    // va voir sans rien décider, et l'on en revient par la gauche.
    let title = |app: &mut App| screen(app, 220, 16).lines().nth(1).unwrap().to_string();
    assert!(title(&mut app).contains("result · lib/route.ts") && title(&mut app).contains(" → change in sort.ts "), "{}", title(&mut app));
    // Sur un écran étroit le chemin du fichier garde sa place, et la ligne
    // d'état dit seule que les flèches mènent ailleurs.
    let narrow = screen(&mut app, 140, 16);
    assert!(narrow.contains("result · lib/route.ts") && !narrow.contains("change in sort.ts") && narrow.contains("← → n N others"), "{narrow}");
    key(&mut app, KeyCode::Right);
    assert!(app.beside() && app.review.is_some());
    assert!(title(&mut app).contains("file · lib/sort.ts") && title(&mut app).contains(" ← the block "), "{}", title(&mut app));
    key(&mut app, KeyCode::Left);
    assert!(app.current == route && title(&mut app).contains(" → change in sort.ts "));
    assert_eq!(app.review.as_ref().unwrap().items[0].verdict, crate::merge::app::Verdict::Open, "regarder n'est pas décider");

    // `Entrée` garde le bloc, et mène à ce qu'il demande ailleurs : sur deux
    // colonnes, les lignes proposées en violet face à celles qu'elles remplacent.
    key(&mut app, KeyCode::Enter);
    assert!(app.review.is_some() && app.beside() && app.file().unwrap().entry.path == "lib/sort.ts");
    let shown = screen(&mut app, 140, 16);
    assert!(shown.contains("elsewhere 1/1 · lib/sort.ts +2 −2 · Enter keeps · Esc refuses"), "{shown}");
    assert!(shown.contains("Kept · here is what it asks elsewhere"), "{shown}");
    assert!(shown.contains("return [\"name\"];") && shown.contains("return [\"rank\", \"name\"];"), "l'avant et l'après : {shown}");
    assert_eq!(colour_of(&mut app, "return [\"rank\""), Some(Color::Indexed(54)));
    assert_eq!(app.sheet().unwrap().line(), Some("  if (idx === \"data\" || !idx) {"), "le curseur est sur la modification");
    // Pendant l'examen, rien d'autre n'écrit, ici non plus.
    press(&mut app, "x");
    assert_eq!(text_of(&app, "lib/sort.ts"), SORT_PORTED);
    // `e` montre les raisons de la proposition qui la demande.
    press(&mut app, "e");
    assert!(screen(&mut app, 140, 20).contains("Ours moved the sort to lib/sort.ts"));
    press(&mut app, "e");

    // Le bloc est jugé : il ne reste rien d'autre vers quoi aller.
    assert!(!title(&mut app).contains('←') && !title(&mut app).contains('→'), "{}", title(&mut app));

    // `Entrée` la garde : l'examen se referme, on revient au conflit.
    key(&mut app, KeyCode::Enter);
    assert!(app.review.is_none() && app.current == route);
    assert!(!title(&mut app).contains("change in"), "l'examen fini, plus d'indication");
    // Hors d'un examen, les flèches sont au curseur, comme avant.
    let col = app.sheet().unwrap().col;
    key(&mut app, KeyCode::Right);
    assert!(app.sheet().unwrap().col == col + 1 && app.current == route);
    assert_eq!(app.flash(), Some("Proposal kept · changed too, not saved yet: lib/sort.ts"));
    assert_eq!(text_of(&app, "lib/sort.ts"), SORT_PORTED);
    assert_eq!(std::fs::read_to_string(dir.join("lib/sort.ts")).unwrap(), SORT_OURS, "toujours rien sur le disque");
    assert_eq!(app.sheet().unwrap().unresolved(), 0);

    // `S` sur le conflit mène au fichier modifié ; `S` l'écrit et le remet à git.
    press(&mut app, "S");
    assert!(app.beside() && app.flash().unwrap().starts_with("Staged lib/route.ts"), "{:?}", app.flash());
    assert_ne!(colour_of(&mut app, "return [\"rank\""), Some(Color::Indexed(54)), "gardée, c'est une retouche comme une autre");
    press(&mut app, "S");
    assert_eq!(std::fs::read_to_string(dir.join("lib/sort.ts")).unwrap(), SORT_PORTED);
    assert_eq!(std::fs::read_to_string(dir.join("lib/route.ts")).unwrap(), ROUTE_OURS);
    // Ce que la fusion a résolu, tel que `gitchange` le montrera : les deux fichiers.
    let resolved = git_out(&dir, &["diff", "--name-only", "AUTO_MERGE", "--", "lib"]);
    assert_eq!(resolved, "lib/route.ts\nlib/sort.ts\n");
    // `u` défait la modification dans son fichier, d'un seul pas.
    while !app.beside() {
        app.apply(Action::File(1));
    }
    press(&mut app, "u");
    assert_eq!(text(&app), SORT_OURS);
    let _ = std::fs::remove_dir_all(dir);
}

/// Garder le bloc et refuser ce qu'il demandait ailleurs laisse une dette : le
/// fichier d'à côté redevient ce qu'il était, et `S` rappelle une fois que le
/// résultat ne tient peut-être pas sans elle.
#[test]
fn a_refused_change_elsewhere_is_remembered() {
    let (dir, mut app) = moved_code("elsewhere-refused");
    let route = app.current;
    let seg = app.sheet().unwrap().pos().seg;
    app.open_review(route, &[seg], vec![moved_proposal()]);
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Esc);
    assert!(app.review.is_none() && app.current == route);
    assert_eq!(app.flash(), Some("Proposal kept · not changed: lib/sort.ts (f opens it)"));
    // Refusée, elle ne laisse rien : le fichier ouvert pour elle s'est refermé.
    assert!(app.files.iter().all(|file| !file.beside), "plus rien à y montrer");
    assert!(app.open_beside("lib/sort.ts") && text(&app) == SORT_OURS && !app.sheet().unwrap().dirty);
    app.current = route;

    // `S` demande d'abord ; toute autre touche que `y` y renonce.
    press(&mut app, "S");
    let shown = screen(&mut app, 140, 16);
    assert!(shown.contains("The change this result needed in lib/sort.ts was refused. Stage it all the same?"), "{shown}");
    press(&mut app, "n");
    assert!(git_out(&dir, &["ls-files", "-u"]).contains("lib/route.ts"), "rien n'est remis à git");
    press(&mut app, "Sy");
    assert!(!git_out(&dir, &["ls-files", "-u"]).contains("lib/route.ts"));
    let _ = std::fs::remove_dir_all(dir);
}

/// Refuser le bloc, c'est refuser ce qu'il demandait ailleurs : tout redevient
/// ce que c'était, dans les deux fichiers.
#[test]
fn refusing_a_proposal_refuses_what_it_asked_elsewhere() {
    let (dir, mut app) = moved_code("elsewhere-cascade");
    let route = app.current;
    let before = text(&app);
    let seg = app.sheet().unwrap().pos().seg;
    app.open_review(route, &[seg], vec![moved_proposal()]);
    key(&mut app, KeyCode::Esc);
    assert!(app.review.is_none() && app.current == route);
    assert_eq!(app.flash(), Some("Proposal refused"));
    assert_eq!(text(&app), before);
    assert!(app.files.iter().all(|file| !file.beside), "le fichier ouvert pour l'examen s'est refermé");
    assert!(app.sheet().unwrap().owed.is_empty(), "rien n'est dû pour un bloc qu'on n'a pas gardé");
    // Un fichier qu'on avait ouvert soi-même, lui, reste ouvert, et tel qu'il était.
    assert!(app.open_beside("lib/sort.ts"));
    app.current = route;
    app.open_review(route, &[seg], vec![moved_proposal()]);
    key(&mut app, KeyCode::Esc);
    assert_eq!(text_of(&app, "lib/sort.ts"), SORT_OURS);
    assert!(app.files.iter().find(|file| file.beside).unwrap().settled());

    // `Alt+Entrée` garde tout d'un coup, le bloc et ce qu'il demande.
    app.open_review(route, &[seg], vec![moved_proposal()]);
    assert!(app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)));
    assert!(app.review.is_none() && app.current == route);
    assert_eq!(text_of(&app, "lib/sort.ts"), SORT_PORTED);
    assert!(text(&app).contains("getDefaultSort(idx)") && app.sheet().unwrap().unresolved() == 0);
    let _ = std::fs::remove_dir_all(dir);
}

/// Plusieurs modifications dans le même fichier : chacune se garde ou se refuse
/// sans déplacer les autres, même quand la première ajoute des lignes.
#[test]
fn several_changes_elsewhere_keep_their_places() {
    let lines = |words: &[&str]| words.iter().map(|word| word.to_string()).collect::<Vec<_>>();
    let first = Elsewhere { path: "lib/sort.ts".to_string(), old: lines(&["  if (idx === \"data\") {"]), new: lines(&["  // by rank", "  if (idx === \"data\" || !idx) {"]), why: String::new() };
    let second = Elsewhere { path: "lib/sort.ts".to_string(), old: lines(&["    return [\"name\"];"]), new: lines(&["    return [\"rank\", \"name\"];"]), why: String::new() };
    let proposal = || Proposal { elsewhere: vec![first.clone(), second.clone()], ..moved_proposal() };
    let both = "export function getDefaultSort(idx) {\n  // by rank\n  if (idx === \"data\" || !idx) {\n    return [\"rank\", \"name\"];\n  }\n}\n";
    let only_first = "export function getDefaultSort(idx) {\n  // by rank\n  if (idx === \"data\" || !idx) {\n    return [\"name\"];\n  }\n}\n";
    let only_second = "export function getDefaultSort(idx) {\n  if (idx === \"data\") {\n    return [\"rank\", \"name\"];\n  }\n}\n";

    for (keys, expected) in [([KeyCode::Enter, KeyCode::Enter], both), ([KeyCode::Enter, KeyCode::Esc], only_first), ([KeyCode::Esc, KeyCode::Enter], only_second)] {
        let (dir, mut app) = moved_code("elsewhere-several");
        let route = app.current;
        let seg = app.sheet().unwrap().pos().seg;
        app.open_review(route, &[seg], vec![proposal()]);
        assert_eq!(text_of(&app, "lib/sort.ts"), both);
        assert!(screen(&mut app, 140, 16).contains("+2 elsewhere"));
        key(&mut app, KeyCode::Enter);
        let shown = screen(&mut app, 140, 16);
        assert!(shown.contains("elsewhere 1/2 · lib/sort.ts +2 −1"), "{shown}");
        key(&mut app, keys[0]);
        // La seconde est là où elle doit être, que la première soit restée ou non.
        assert_eq!(app.sheet().unwrap().line(), Some("    return [\"rank\", \"name\"];"));
        assert!(screen(&mut app, 140, 16).contains("elsewhere 2/2 · lib/sort.ts +1 −1"));
        key(&mut app, keys[1]);
        assert!(app.review.is_none());
        assert_eq!(text_of(&app, "lib/sort.ts"), expected);
        check(&app.files.iter().find(|file| file.beside).unwrap().sheet().unwrap().doc);
        // `S` rappelle ce qui a été refusé, pas ce qui a été gardé.
        press(&mut app, "S");
        assert_eq!(app.confirm.is_some(), expected != both);
        key(&mut app, KeyCode::Esc);
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Une modification qui ne trouve pas sa place n'est pas perdue : elle rejoint
/// ce qu'il reste à vérifier, avec la raison, et ne retient pas l'examen.
#[test]
fn a_change_elsewhere_that_cannot_be_placed_is_told() {
    let (dir, mut app) = moved_code("elsewhere-lost");
    let route = app.current;
    let seg = app.sheet().unwrap().pos().seg;
    // Le fichier a bougé depuis que le modèle l'a lu : ses lignes n'y sont plus.
    assert!(app.open_beside("lib/sort.ts"));
    press(&mut app, "jdd");
    app.current = route;
    let lost = Elsewhere { path: "a.txt".to_string(), old: vec!["one".to_string()], new: vec!["ONE".to_string()], why: String::new() };
    let proposal = Proposal { elsewhere: vec![moved_proposal().elsewhere[0].clone(), lost], ..moved_proposal() };
    app.open_review(route, &[seg], vec![proposal]);
    let review = app.review.as_ref().unwrap();
    assert!(review.follows.is_empty() && !review.several());
    let shown = screen(&mut app, 140, 16);
    assert!(shown.contains("proposal · Enter keeps it · Esc refuses · e why, and what to check") && !shown.contains(" elsewhere"), "{shown}");
    press(&mut app, "e");
    let panel = screen(&mut app, 140, 24);
    assert!(panel.contains("A change proposed in lib/sort.ts could not be placed: the lines it replaces"), "{panel}");
    assert!(panel.contains("It was meant to: theirs sorts by rank"), "{panel}");
    assert!(panel.contains("A change proposed in a.txt could not be placed: that file is in conflict"), "{panel}");
    let _ = std::fs::remove_dir_all(dir);
}

/// À plusieurs blocs, chaque proposition est suivie de ce qu'elle demande
/// ailleurs : on juge un bloc et ses suites avant de passer au bloc suivant.
#[test]
fn each_block_is_followed_by_what_it_asks_elsewhere() {
    let base = "a\nb\nc\nd\ne\nf\ng\nh\ni\n";
    let dir = make_conflict(
        "elsewhere-order",
        &[
            ("pair.txt", base, Some("a\nB ours\nc\nd\ne\nf\ng\nH ours\ni\n"), Some("a\nB theirs\nc\nd\ne\nf\ng\nH theirs\ni\n")),
            ("plain.txt", "one\ntwo\n", Some("one\ntwo\n"), Some("one\ntwo\n")),
        ],
    );
    let mut app = open(&dir);
    while !app.file().is_some_and(|file| file.entry.path == "pair.txt") {
        app.apply(Action::File(1));
    }
    let pair = app.current;
    let doc = &app.sheet().unwrap().doc;
    let segs: Vec<usize> = (0..doc.segs.len()).filter(|seg| doc.segs[*seg].kind == Kind::Conflict).collect();
    let edit = Elsewhere { path: "plain.txt".to_string(), old: vec!["two".to_string()], new: vec!["TWO".to_string()], why: String::new() };
    // La modification vient avec le second bloc de la demande, qui est le premier du fichier.
    let proposals = vec![proposal_for(1, "H both"), Proposal { elsewhere: vec![edit], ..proposal_for(0, "B both") }];
    app.open_review(pair, &segs, proposals);
    let status = |app: &mut App| screen(app, 150, 16).lines().last().unwrap().to_string();
    assert!(status(&mut app).contains("block 1/2 · proposal · +1 elsewhere"), "{}", status(&mut app));
    press(&mut app, "n");
    assert!(app.beside() && status(&mut app).contains("elsewhere 1/1 · plain.txt +1 −1"), "{}", status(&mut app));
    // `Tab` n'a pas d'autre idée à montrer pour une modification faite ailleurs.
    key(&mut app, KeyCode::Tab);
    assert_eq!(app.flash(), Some("The other ideas are those of the block: n N go back to it"));
    press(&mut app, "n");
    assert!(app.current == pair && status(&mut app).contains("block 2/2 · proposal"), "{}", status(&mut app));
    assert!(!status(&mut app).contains("+1 elsewhere"), "le second bloc ne demande rien");
    press(&mut app, "N");
    assert!(app.beside());
    press(&mut app, "N");
    assert!(app.current == pair && status(&mut app).contains("block 1/2"));
    // À trois, l'écran dit ce qu'il y a de chaque côté.
    let title = |app: &mut App| screen(app, 240, 16).lines().nth(1).unwrap().to_string();
    assert!(title(&mut app).contains(" ← block 2 · change in plain.txt → "), "{}", title(&mut app));
    key(&mut app, KeyCode::Right);
    assert!(app.beside() && title(&mut app).contains(" ← block 1 · block 2 → "), "{}", title(&mut app));
    key(&mut app, KeyCode::Left);
    assert!(app.current == pair);

    // Garder le premier bloc mène à sa suite, puis au second bloc.
    key(&mut app, KeyCode::Enter);
    assert!(app.beside());
    key(&mut app, KeyCode::Enter);
    assert!(app.current == pair && status(&mut app).contains("block 2/2"));
    key(&mut app, KeyCode::Esc);
    assert!(app.review.is_none());
    assert_eq!(app.flash(), Some("1 kept, 1 refused · changed too, not saved yet: plain.txt"));
    assert_eq!(text_of(&app, "plain.txt"), "one\nTWO\n");
    assert!(text(&app).contains("B both") && !text(&app).contains("H both"));
    let _ = std::fs::remove_dir_all(dir);
}

/// Des touches au hasard pendant l'examen d'une proposition qui touche deux
/// fichiers : les documents restent sains, et l'examen finit toujours par se
/// refermer sans rien laisser de bancal.
#[test]
fn any_keys_keep_a_review_across_files_sound() {
    let lines = |words: &[&str]| words.iter().map(|word| word.to_string()).collect::<Vec<_>>();
    let extra = Elsewhere { path: "notes.txt".to_string(), old: lines(&["un"]), new: Vec::new(), why: String::new() };
    let keys = [
        KeyCode::Enter, KeyCode::Esc, KeyCode::Tab, KeyCode::BackTab, KeyCode::Char('n'), KeyCode::Char('N'), KeyCode::Char('e'),
        KeyCode::Char('j'), KeyCode::Char('k'), KeyCode::Char('u'), KeyCode::Char('x'), KeyCode::Char('>'), KeyCode::Char('<'),
        KeyCode::Char('f'), KeyCode::Char('S'), KeyCode::Char('G'), KeyCode::Char('i'), KeyCode::Char('d'), KeyCode::Char('}'),
    ];
    let mut seed = 99u32;
    let mut next = move |below: usize| {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
        (seed >> 16) as usize % below
    };
    let (dir, mut app) = moved_code("elsewhere-fuzz");
    while !app.file().is_some_and(|file| file.entry.path == "lib/route.ts") {
        app.apply(Action::File(-1));
    }
    let route = app.current;
    for round in 0..40 {
        // Une nouvelle demande sur le conflit, s'il est encore là pour la recevoir.
        app.current = route;
        if app.review.is_none() {
            let doc = &app.sheet().unwrap().doc;
            if let Some(seg) = (0..doc.segs.len()).find(|seg| doc.segs[*seg].kind == Kind::Conflict) {
                let proposal = Proposal { elsewhere: vec![moved_proposal().elsewhere[0].clone(), extra.clone()], ..moved_proposal() };
                app.open_review(route, &[seg], vec![proposal]);
            }
        }
        for step in 0..30 {
            if next(9) == 0 {
                app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
            }
            key(&mut app, keys[next(keys.len())]);
            for file in &app.files {
                if let Some(sheet) = file.sheet() {
                    check(&sheet.doc);
                    assert!(sheet.row < sheet.doc.rows().max(1), "tour {round}, pas {step}");
                }
            }
            if step % 3 == 0 {
                screen(&mut app, 40 + next(120) as u16, 8 + next(40) as u16);
            }
        }
        // On sort de ce qui retient les touches, puis de l'examen.
        for _ in 0..8 {
            key(&mut app, KeyCode::Esc);
        }
        assert!(app.review.is_none(), "tour {round} : Échap finit par refermer l'examen");
    }
    let _ = std::fs::remove_dir_all(dir);
}
