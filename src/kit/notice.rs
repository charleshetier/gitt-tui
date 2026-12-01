//! Ce qu'un outil dit en passant : un message éphémère, en bas de l'écran, et la
//! copie dans le presse-papier du système.

use std::time::{Duration, Instant};

/// Durée d'affichage d'un message éphémère.
const FLASH: Duration = Duration::from_millis(1500);

/// Message éphémère (copie faite, butée atteinte), effacé de lui-même.
#[derive(Default)]
pub struct Flash(Option<(String, Instant)>);

impl Flash {
    pub fn set(&mut self, text: impl Into<String>) {
        self.0 = Some((text.into(), Instant::now()));
    }

    pub fn text(&self) -> Option<&str> {
        self.0.as_ref().map(|(text, _)| text.as_str())
    }

    pub fn is_shown(&self) -> bool {
        self.0.is_some()
    }

    /// Efface le message une fois son temps écoulé ; vrai s'il vient de l'être.
    pub fn expire(&mut self) -> bool {
        let over = self.0.as_ref().is_some_and(|(_, since)| since.elapsed() >= FLASH);
        if over {
            self.0 = None;
        }
        over
    }
}

/// Ce qu'une copie tient : des lignes entières, ou un bout de ligne. Coller
/// n'en fait pas la même chose — des lignes s'insèrent entre deux lignes, un
/// bout de ligne au milieu du texte.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Copied {
    #[default]
    Chars,
    Lines,
}

/// Presse-papier du système, ouvert à la première copie, doublé d'un registre
/// à nous. Les deux comptent : le registre fait vivre le copier-coller là où il
/// n'y a pas de presse-papiers — une session distante, un terminal sans
/// serveur graphique — et le presse-papiers le fait vivre avec le reste de la
/// machine.
#[derive(Default)]
pub struct Clipboard {
    board: Option<arboard::Clipboard>,
    /// La dernière copie faite d'ici, et ce qu'elle tient. Le système, lui, ne
    /// retient que du texte.
    mine: Option<(String, Copied)>,
}

impl Clipboard {
    /// Copie `text` ; faux si le presse-papier n'est pas disponible.
    pub fn copy(&mut self, text: &str) -> bool {
        if self.board.is_none() {
            self.board = arboard::Clipboard::new().ok();
        }
        self.board.as_mut().is_some_and(|clipboard| clipboard.set_text(text).is_ok())
    }

    /// Ce qu'il y a à coller : ce que le système tient, et sinon notre registre.
    /// Un texte venu d'ailleurs qui finit par un saut de ligne tient des lignes
    /// entières, comme le veut l'usage de vi.
    pub fn paste(&mut self) -> Option<(String, Copied)> {
        if self.board.is_none() {
            self.board = arboard::Clipboard::new().ok();
        }
        let outside = self.board.as_mut().and_then(|board| board.get_text().ok()).filter(|text| !text.is_empty());
        match (outside, &self.mine) {
            // Notre propre copie : on sait ce qu'elle tient.
            (Some(text), Some((mine, kind))) if *mine == text => Some((text, *kind)),
            (Some(text), _) => match text.ends_with('\n') {
                true => Some((text.trim_end_matches('\n').to_string(), Copied::Lines)),
                false => Some((text, Copied::Chars)),
            },
            (None, Some((mine, kind))) => Some((mine.clone(), *kind)),
            (None, None) => None,
        }
    }

    /// Copie en retenant son type, et dit ce qui a été fait.
    pub fn yank_and_tell(&mut self, text: &str, kind: Copied) -> String {
        let said = self.tell(text);
        self.mine = Some((text.to_string(), kind));
        said
    }

    /// La dernière copie faite d'ici, pour les tests.
    #[cfg(test)]
    pub fn taken(&self) -> Option<String> {
        self.mine.as_ref().map(|(text, _)| text.clone())
    }

    /// Copie `text` et dit ce qui a été fait, pour le message éphémère. Toute
    /// copie nourrit le registre : un message de commit pris dans `gitlog` se
    /// colle dans `gitmerge`, presse-papiers système ou non.
    pub fn copy_and_tell(&mut self, text: &str) -> String {
        // Plusieurs lignes se recollent comme des lignes entières.
        let kind = match text.contains('\n') {
            true => Copied::Lines,
            false => Copied::Chars,
        };
        self.yank_and_tell(text, kind)
    }

    /// Le message à montrer, la copie faite.
    fn tell(&mut self, text: &str) -> String {
        // Un extrait de plusieurs lignes ne tient pas dans le message.
        let said = match text.lines().count() {
            lines if lines > 1 => format!("Copied {lines} lines"),
            _ => format!("Copied: {}", text.trim()),
        };
        match self.copy(text) {
            // Sans presse-papiers, la copie sert ici et nulle part ailleurs.
            false => format!("{said} · here only, no system clipboard"),
            true => said,
        }
    }
}
