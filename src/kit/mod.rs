//! Tronc commun de la suite : ce que tous les outils partagent.

pub mod config;
pub mod edit;
pub mod find;
pub mod git;
pub mod history;
pub mod notice;
pub mod nvim;
pub mod paint;
pub mod syntax;
pub mod term;
pub mod theme;

/// Outil de la suite.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tool {
    /// `gitlog` : le graphe des commits, puis le détail de celui qu'on ouvre.
    Log,
    /// `gitchange` : ce qui n'est pas encore commité, sans le graphe. Le détail
    /// est ouvert d'emblée : liste des fichiers, diff, fichier entier.
    Changes,
    /// `gitmerge` : les fichiers en conflit, sur trois colonnes, le résultat au milieu.
    Merge,
}

impl Tool {
    /// Tous les outils de la suite, dans l'ordre où ils sont nés.
    pub const ALL: [Tool; 3] = [Tool::Log, Tool::Changes, Tool::Merge];

    /// Nom de la commande.
    pub fn name(self) -> &'static str {
        match self {
            Tool::Log => "gitlog",
            Tool::Changes => "gitchange",
            Tool::Merge => "gitmerge",
        }
    }

    /// Actions de l'outil et leur touche d'origine, pour les redéfinir.
    pub fn bindings(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Tool::Log | Tool::Changes => crate::log::keys::BINDINGS,
            Tool::Merge => crate::merge::keys::BINDINGS,
        }
    }
}
