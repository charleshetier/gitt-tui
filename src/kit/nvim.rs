//! Le Neovim qui héberge l'outil. Lancé dans un terminal de Neovim — celui de
//! Snacks sous LazyVim, ou `:terminal` — un outil reçoit dans `$NVIM` l'adresse
//! de l'instance qui l'a ouvert, et peut lui demander d'ouvrir un fichier :
//! dans la fenêtre d'où l'on vient, le terminal masqué, ou dans un onglet.

use std::io::Read;
use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// Ce que Neovim exécute pour ouvrir le fichier.
const OPEN: &str = include_str!("nvim_open.lua");

/// Temps laissé à Neovim pour répondre : au-delà, il est occupé ailleurs — une
/// question posée à l'écran — et l'outil ne doit pas se figer avec lui.
const PATIENCE: Duration = Duration::from_secs(2);

/// Où le fichier s'ouvre.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Dans la fenêtre d'où l'outil a été appelé ; son terminal est masqué, et
    /// l'outil continue de tourner derrière.
    Window,
    /// Dans un nouvel onglet ; l'outil reste où il est.
    Tab,
}

/// Le Neovim d'où l'outil a été lancé, s'il y en a un.
#[derive(Default)]
pub struct Host {
    /// Son adresse, telle que `$NVIM` la donne aux programmes de ses terminaux.
    server: Option<String>,
    /// Sous test : ce qu'on lui aurait demandé, retenu au lieu d'être demandé.
    #[cfg(test)]
    pub asked: Option<Vec<(PathBuf, usize, Place)>>,
}

impl Host {
    /// Lit l'adresse dans l'environnement. Sous test, il n'y a jamais de
    /// Neovim : la suite de tests se lance volontiers depuis l'un de ses
    /// terminaux, et n'a rien à y ouvrir.
    pub fn from_env() -> Host {
        let server = std::env::var("NVIM").ok().filter(|server| !server.is_empty() && !cfg!(test));
        Host {
            server,
            #[cfg(test)]
            asked: None,
        }
    }

    /// Un Neovim de test, qui retient ce qu'on lui demande.
    #[cfg(test)]
    pub fn recording() -> Host {
        Host { server: None, asked: Some(Vec::new()) }
    }

    /// Ouvre `path` sur `line` — comptée de 1, et 0 pour n'en viser aucune.
    /// L'erreur est le message à montrer.
    pub fn open(&mut self, path: &Path, line: usize, place: Place) -> Result<(), String> {
        #[cfg(test)]
        if let Some(asked) = &mut self.asked {
            asked.push((path.to_path_buf(), line, place));
            return Ok(());
        }
        let Some(server) = &self.server else {
            return Err("Not inside Neovim: e and E open the file in the Neovim this tool runs in".to_string());
        };
        let Some(path) = path.to_str() else {
            return Err("The path of this file is not valid Unicode: Neovim cannot be asked for it".to_string());
        };
        ask(server, &expression(path, line, place))
    }
}

/// L'expression Vim qui ouvre le fichier : le Lua tient dans une chaîne entre
/// apostrophes, ses arguments dans une liste.
fn expression(path: &str, line: usize, place: Place) -> String {
    format!("luaeval({}, [{}, {line}, {}])", quoted(&lua()), quoted(path), u8::from(place == Place::Tab))
}

/// Le Lua sur une ligne, sans ses commentaires : un argument de commande.
fn lua() -> String {
    let lines = OPEN.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with("--"));
    lines.collect::<Vec<_>>().join(" ")
}

/// Chaîne Vim entre apostrophes : rien ne s'y échappe, sauf l'apostrophe, qui
/// se double.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// Fait évaluer `expression` par le Neovim à l'adresse `server`. Le client n'a
/// ni entrée ni sortie : avec un terminal sous la main, il y écrirait par-dessus
/// l'écran de l'outil.
fn ask(server: &str, expression: &str) -> Result<(), String> {
    let mut client = Command::new("nvim")
        .args(["--headless", "--server", server, "--remote-expr", expression])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|why| format!("Cannot run nvim: {why}"))?;
    let since = Instant::now();
    let status = loop {
        match client.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if since.elapsed() < PATIENCE => sleep(Duration::from_millis(5)),
            Ok(None) => {
                let _ = client.kill();
                let _ = client.wait();
                return Err("Neovim does not answer: is it waiting for you?".to_string());
            }
            Err(why) => return Err(format!("Cannot run nvim: {why}")),
        }
    };
    if status.success() {
        return Ok(());
    }
    // Ce que le client a à dire tient en quelques lignes : la première suffit.
    let mut said = String::new();
    if let Some(mut stderr) = client.stderr.take() {
        let _ = stderr.read_to_string(&mut said);
    }
    let why = said.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("it gave no reason");
    Err(format!("Neovim refused: {why}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lua_fits_in_a_vim_string() {
        let lua = lua();
        // Une apostrophe fermerait la chaîne ; un commentaire sur la même ligne
        // avalerait la suite, une fois les lignes jointes.
        assert!(!lua.contains('\''), "an apostrophe in the Lua: {lua}");
        assert!(!lua.contains("--"), "a comment left in the Lua: {lua}");
        assert!(lua.starts_with("(function(args)") && lua.ends_with("end)(_A)"));
    }

    #[test]
    fn the_expression_names_the_file_the_line_and_the_place() {
        let here = expression("/repo/src/main.rs", 42, Place::Window);
        assert!(here.starts_with("luaeval('(function(args)"));
        assert!(here.ends_with("end)(_A)', ['/repo/src/main.rs', 42, 0])"));
        let tab = expression("/repo/src/main.rs", 0, Place::Tab);
        assert!(tab.ends_with("['/repo/src/main.rs', 0, 1])"));
    }

    #[test]
    fn a_path_cannot_leave_its_string() {
        // Une apostrophe se double ; l'antislash de Windows ne s'échappe pas.
        assert_eq!(quoted("it's here.txt"), "'it''s here.txt'");
        assert_eq!(quoted(r"C:\repo\a b.rs"), r"'C:\repo\a b.rs'");
        let sly = expression("x', 1, 1]) | call system('id') | echo luaeval('1", 1, Place::Window);
        assert!(sly.ends_with("['x'', 1, 1]) | call system(''id'') | echo luaeval(''1', 1, 0])"));
    }
}
