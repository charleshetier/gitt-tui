//! Configuration facultative de la suite, lue une fois au démarrage. Trois
//! fichiers, chacun indépendant : les raccourcis, le thème de la coloration
//! syntaxique, et les fournisseurs de modèles d'IA. Sans eux, les outils se
//! comportent comme s'ils n'existaient pas ; un fichier illisible est signalé,
//! jamais fatal.
//!
//! Les fichiers sont du JSON, où les commentaires `//` et `/* */` sont admis,
//! comme dans les `jsonc` d'opencode et de VS Code.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::{Map, Value};

use crate::kit::Tool;

/// Nom du dossier de configuration, sous le dossier de configuration du système.
const FOLDER: &str = "gitt";

/// Dossier de configuration : `GITT_CONFIG` s'il est posé, sinon celui du
/// système. Sous Linux et macOS, `XDG_CONFIG_HOME` ou `~/.config` ; sous
/// Windows, `%APPDATA%`, qui est le dossier des réglages d'application.
pub fn dir() -> Option<PathBuf> {
    if let Some(chosen) = std::env::var_os("GITT_CONFIG") {
        return Some(PathBuf::from(chosen));
    }
    let home = |name: &str, under: &str| {
        std::env::var_os(name).map(PathBuf::from).filter(|path| path.is_absolute()).map(|path| path.join(under))
    };
    let base = match cfg!(windows) {
        true => home("APPDATA", ""),
        false => home("XDG_CONFIG_HOME", "").or_else(|| home("HOME", ".config")),
    };
    Some(base?.join(FOLDER))
}

/// La configuration de cette session. Lue au premier appel, puis gardée. Les
/// tests ne lisent pas celle de la machine : ils doivent donner le même
/// résultat partout.
pub fn config() -> &'static Config {
    static CONFIG: OnceLock<Config> = OnceLock::new();
    CONFIG.get_or_init(|| match cfg!(test) {
        true => Config::default(),
        false => dir().map_or_else(Config::default, |dir| Config::read(&dir)),
    })
}

#[derive(Debug, Default)]
pub struct Config {
    /// Touches redéfinies, par outil.
    keys: HashMap<Tool, Bindings>,
    /// Teintes de la coloration syntaxique : le sélecteur de portée, et sa
    /// couleur. Elles s'ajoutent au thème intégré, ou en remplacent une règle.
    pub theme: Vec<(String, u32)>,
    pub providers: Providers,
    /// Fichiers de consignes ajoutés à ce qu'on demande au modèle, dans le
    /// format d'opencode : c'est là qu'on met les usages de la maison, ou la
    /// langue dans laquelle on veut les explications.
    pub instructions: Vec<String>,
    /// Ce qui n'a pas pu être lu, à dire à l'utilisateur.
    pub notes: Vec<String>,
}

impl Config {
    /// Lit les trois fichiers d'un dossier ; ceux qui manquent ne font rien.
    pub fn read(dir: &Path) -> Config {
        let mut config = Config::default();
        let mut file = |name: &str, read: &mut dyn FnMut(&mut Config, &Value) -> Vec<String>| {
            let path = dir.join(name);
            let Some(text) = std::fs::read_to_string(&path).ok() else { return };
            match serde_json::from_str::<Value>(&as_json(&text)) {
                Ok(value) => {
                    let notes = read(&mut config, &value);
                    config.notes.extend(notes.into_iter().map(|note| format!("{name}: {note}")));
                }
                Err(err) => config.notes.push(format!("{name}: {err}")),
            }
        };
        file("keys.json", &mut |config, value| config.read_keys(value));
        file("theme.json", &mut |config, value| config.read_theme(value));
        file("providers.json", &mut |config, value| config.read_providers(value));
        config
    }

    /// Ce qu'il y a à dire de la configuration au démarrage, s'il y a lieu :
    /// le premier ennui, et le nombre de ceux qui suivent.
    pub fn first_note(&self) -> Option<String> {
        let first = self.notes.first()?;
        Some(match self.notes.len() {
            1 => first.clone(),
            count => format!("{first} (and {} more)", count - 1),
        })
    }

    /// Touches de cet outil, redéfinies ou non.
    pub fn keys(&self, tool: Tool) -> &Bindings {
        static NONE: OnceLock<Bindings> = OnceLock::new();
        self.keys.get(&tool).unwrap_or_else(|| NONE.get_or_init(Bindings::default))
    }

    /// `{ "gitlog": { "wrap": "w" }, "all": { "help": "F1" } }`
    fn read_keys(&mut self, value: &Value) -> Vec<String> {
        let mut notes = Vec::new();
        let Some(sections) = value.as_object() else { return vec!["expected an object of tools".to_string()] };
        // Pour chaque outil : l'action, la touche voulue et son écriture.
        let mut wanted: HashMap<Tool, HashMap<String, (KeyEvent, String)>> = HashMap::new();
        for (section, bindings) in sections {
            let tools: Vec<Tool> = match section.as_str() {
                "all" => Tool::ALL.to_vec(),
                name => match Tool::ALL.iter().find(|tool| tool.name() == name) {
                    Some(tool) => vec![*tool],
                    None => {
                        notes.push(format!("no tool named {name}"));
                        continue;
                    }
                },
            };
            let Some(bindings) = bindings.as_object() else {
                notes.push(format!("{section}: expected an object of shortcuts"));
                continue;
            };
            for (action, key_text) in bindings {
                let Some(key) = key_text.as_str().and_then(parse_key) else {
                    notes.push(format!("{section}.{action}: {key_text} is not a key"));
                    continue;
                };
                let spelling = key_text.as_str().unwrap_or_default().to_string();
                for tool in &tools {
                    // Une section d'outil l'emporte sur « all », quel que soit l'ordre.
                    let chosen = wanted.entry(*tool).or_default();
                    if section == "all" && chosen.contains_key(action) {
                        continue;
                    }
                    chosen.insert(action.clone(), (key, spelling.clone()));
                }
            }
        }
        // Les outils dans un ordre fixe : les ennuis se lisent toujours pareil.
        let mut tools: Vec<(Tool, _)> = wanted.into_iter().collect();
        tools.sort_by_key(|(tool, _)| tool.name());
        for (tool, bindings) in tools {
            let (keys, said) = Bindings::new(tool.bindings(), bindings);
            notes.extend(said.into_iter().map(|note| format!("{}: {note}", tool.name())));
            self.keys.insert(tool, keys);
        }
        notes
    }

    /// `{ "comment": "#6A9955", "keyword, storage": "#569CD6" }`
    fn read_theme(&mut self, value: &Value) -> Vec<String> {
        let mut notes = Vec::new();
        let Some(rules) = value.as_object() else { return vec!["expected an object of scopes".to_string()] };
        for (scope, color) in rules {
            let Some(color) = color.as_str().and_then(parse_color) else {
                notes.push(format!("{scope}: {color} is not a #rrggbb colour"));
                continue;
            };
            self.theme.push((scope.clone(), color));
        }
        notes
    }

    /// Le format d'opencode : `{ "provider": { … }, "model": "fournisseur/modèle" }`.
    fn read_providers(&mut self, value: &Value) -> Vec<String> {
        let mut notes = Vec::new();
        if let Some(model) = value.get("model") {
            match model.as_str().and_then(|name| name.split_once('/')) {
                Some((provider, model)) => self.providers.default = Some((provider.to_string(), model.to_string())),
                None => notes.push("model: expected \"provider/model\"".to_string()),
            }
        }
        // `instructions` : un fichier, ou plusieurs.
        match value.get("instructions") {
            None => {}
            Some(Value::String(path)) => self.instructions.push(path.clone()),
            Some(Value::Array(paths)) => self.instructions.extend(paths.iter().filter_map(Value::as_str).map(str::to_string)),
            Some(_) => notes.push("instructions: expected a file path, or a list of them".to_string()),
        }
        let Some(providers) = value.get("provider") else { return notes };
        let Some(providers) = providers.as_object() else { return vec!["provider: expected an object".to_string()] };
        for (id, provider) in providers {
            let text = |key: &str| provider.get(key).and_then(Value::as_str).map(str::to_string);
            let options = provider.get("options");
            let option = |key: &str| options.and_then(|options| options.get(key)).and_then(Value::as_str).map(str::to_string);
            let models = provider.get("models").and_then(Value::as_object);
            let models = models
                .map(|models| {
                    models
                        .iter()
                        .map(|(id, model)| {
                            let name = model.get("name").and_then(Value::as_str).unwrap_or(id);
                            let options = model.get("options").and_then(Value::as_object).cloned().unwrap_or_default();
                            let output = model.pointer("/limit/output").and_then(Value::as_u64);
                            let interleaved = model.pointer("/interleaved/field").and_then(Value::as_str).map(str::to_string);
                            Model { id: id.clone(), name: name.to_string(), options, output, interleaved }
                        })
                        .collect()
                })
                .unwrap_or_default();
            // L'URL ne cache rien : on développe ses `{env:…}` tout de suite,
            // et si la variable manque on garde le texte en le signalant.
            let base_url = option("baseURL").map(|url| match expand(&url) {
                Ok(expanded) => expanded,
                Err(why) => {
                    notes.push(format!("provider.{id}.options.baseURL: {why}"));
                    url
                }
            });
            self.providers.list.push(Provider {
                name: text("name").unwrap_or_else(|| id.clone()),
                id: id.clone(),
                npm: text("npm"),
                base_url,
                api_key: option("apiKey").as_deref().map(Secret::parse),
                headers: headers(options, &mut notes, id),
                models,
            });
        }
        self.providers.list.sort_by(|a, b| a.id.cmp(&b.id));
        notes
    }
}

/// Un fournisseur de modèles, tel qu'opencode le décrit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provider {
    pub id: String,
    pub name: String,
    /// Paquet npm du client, pour les fournisseurs qu'opencode ne connaît pas.
    pub npm: Option<String>,
    pub base_url: Option<String>,
    /// Où est la clé, telle que le fichier la désigne : rien n'est lu avant
    /// [`Secret::read`], et la configuration ne garde jamais la clé elle-même
    /// quand elle vit ailleurs que dans le fichier.
    pub api_key: Option<Secret>,
    /// `options.headers` : ce qu'un portail d'entreprise exige en plus de la clé.
    pub headers: Vec<(String, String)>,
    pub models: Vec<Model>,
}

impl Provider {
    /// Un fournisseur dont on ne sait que le nom : celui que `model` désigne
    /// sans qu'aucun bloc `provider` le décrive.
    pub fn named(id: &str) -> Provider {
        Provider {
            id: id.to_string(),
            name: id.to_string(),
            npm: None,
            base_url: None,
            api_key: None,
            headers: Vec::new(),
            models: Vec::new(),
        }
    }

    /// Ce que la configuration dit d'un de ses modèles.
    pub fn model(&self, id: &str) -> Option<&Model> {
        self.models.iter().find(|model| model.id == id)
    }

    /// La clé à présenter : celle du fichier, et sinon la variable
    /// d'environnement que les clients attendent par convention.
    pub fn key(&self) -> Secret {
        self.api_key.clone().unwrap_or_else(|| Secret::Env(variable(&self.id)))
    }
}

/// `anthropic` → `ANTHROPIC_API_KEY`, la convention des clients d'opencode.
fn variable(id: &str) -> String {
    let name: String =
        id.chars().map(|letter| if letter.is_ascii_alphanumeric() { letter.to_ascii_uppercase() } else { '_' }).collect();
    format!("{name}_API_KEY")
}

#[cfg(test)]
impl Config {
    /// Une configuration lue depuis des fichiers écrits pour l'occasion. Les
    /// tests des autres modules passent par là.
    pub(crate) fn of(files: &[(&str, &str)]) -> Config {
        let name: String = files.iter().map(|(file, _)| *file).collect::<String>().chars().filter(char::is_ascii_alphanumeric).collect();
        let dir = std::env::temp_dir().join(format!("gitt-config-{name}-{:?}", std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (file, text) in files {
            std::fs::write(dir.join(file), text).unwrap();
        }
        let config = Config::read(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        config
    }
}

/// Les en-têtes d'un fournisseur, leurs `{env:…}` développés. Ce qui ne se lit
/// pas est signalé et laissé de côté : un en-tête manquant ne doit pas empêcher
/// le reste de la configuration de servir.
fn headers(options: Option<&Value>, notes: &mut Vec<String>, id: &str) -> Vec<(String, String)> {
    let Some(headers) = options.and_then(|options| options.get("headers")) else { return Vec::new() };
    let Some(headers) = headers.as_object() else {
        notes.push(format!("provider.{id}.options.headers: expected an object"));
        return Vec::new();
    };
    headers
        .iter()
        .filter_map(|(name, value)| {
            let Some(value) = value.as_str() else {
                notes.push(format!("provider.{id}.options.headers.{name}: expected a text"));
                return None;
            };
            match expand(value) {
                Ok(value) => Some((name.clone(), value)),
                Err(why) => {
                    notes.push(format!("provider.{id}.options.headers.{name}: {why}"));
                    None
                }
            }
        })
        .collect()
}

/// Où se trouve une clé d'API. Les clés n'ont pas à être écrites dans la
/// configuration : `{env:MA_VARIABLE}` les prend dans l'environnement, et
/// `{file:chemin}` dans un fichier, comme chez opencode.
#[derive(Clone, PartialEq, Eq)]
pub enum Secret {
    /// Écrite en clair dans le fichier de configuration.
    Text(String),
    /// Dans une variable d'environnement, nommée ici.
    Env(String),
    /// Dans un fichier, dont voici le chemin.
    File(String),
}

impl Secret {
    /// Lit `{env:NOM}` et `{file:chemin}` ; tout le reste est la clé elle-même.
    fn parse(text: &str) -> Self {
        match placeholder(text) {
            Some(("env", name)) => Secret::Env(name.to_string()),
            Some(("file", path)) => Secret::File(path.to_string()),
            _ => Secret::Text(text.to_string()),
        }
    }

    /// La clé, lue maintenant. L'erreur dit ce qui manque, sans rien supposer :
    /// une variable vide vaut une variable absente.
    pub fn read(&self) -> Result<String, String> {
        match self {
            Secret::Text(text) => expand(text),
            Secret::Env(name) => match std::env::var(name) {
                Ok(value) if !value.trim().is_empty() => Ok(value),
                Ok(_) => Err(format!("${name} is empty")),
                Err(_) => Err(format!("${name} is not set")),
            },
            Secret::File(path) => match std::fs::read_to_string(home(path)) {
                Err(why) => Err(format!("{path}: {why}")),
                Ok(read) if read.trim().is_empty() => Err(format!("{path} is empty")),
                Ok(read) => Ok(read.trim().to_string()),
            },
        }
    }

    /// D'où vient la clé, pour en parler sans la montrer.
    pub fn source(&self) -> String {
        match self {
            Secret::Text(_) => "the configuration file".to_string(),
            Secret::Env(name) => format!("${name}"),
            Secret::File(path) => path.clone(),
        }
    }
}

/// Jamais la clé dans une trace : `Config` dérive `Debug`.
impl fmt::Debug for Secret {
    fn fmt(&self, screen: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Secret::Text(_) => screen.write_str("Text(hidden)"),
            Secret::Env(name) => write!(screen, "Env(${name})"),
            Secret::File(path) => write!(screen, "File({path})"),
        }
    }
}

/// Un chemin de clé, où `~` vaut le dossier de l'utilisateur.
fn home(path: &str) -> PathBuf {
    let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) else { return PathBuf::from(path) };
    match std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        Some(home) => PathBuf::from(home).join(rest),
        None => PathBuf::from(path),
    }
}

/// `{env:NOM}` ou `{file:chemin}`, pris en entier.
fn placeholder(text: &str) -> Option<(&str, &str)> {
    let inside = text.strip_prefix('{')?.strip_suffix('}')?;
    let (kind, rest) = inside.split_once(':')?;
    matches!(kind, "env" | "file").then_some((kind, rest))
}

/// Remplace les `{env:NOM}` et `{file:chemin}` d'un texte ; le reste, accolades
/// comprises, passe tel quel.
fn expand(text: &str) -> Result<String, String> {
    let mut done = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        let Some(end) = rest[start..].find('}').map(|at| start + at) else { break };
        done.push_str(&rest[..start]);
        match placeholder(&rest[start..=end]) {
            Some(_) => done.push_str(&Secret::parse(&rest[start..=end]).read()?),
            None => done.push_str(&rest[start..=end]),
        }
        rest = &rest[end + 1..];
    }
    done.push_str(rest);
    Ok(done)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    pub id: String,
    pub name: String,
    /// `models.<id>.options` d'opencode : ce qui s'ajoute à la requête —
    /// `temperature`, `top_p`, et tout ce que le serveur accepte, par exemple
    /// le `chat_template_kwargs` d'un vLLM.
    pub options: Map<String, Value>,
    /// `models.<id>.limit.output` : jetons accordés à la réponse.
    pub output: Option<u64>,
    /// `models.<id>.interleaved.field` : le champ où ce modèle attend de
    /// retrouver son raisonnement des tours passés, s'il le relit.
    pub interleaved: Option<String>,
}

/// Les fournisseurs déclarés, et celui qui sert par défaut.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Providers {
    pub list: Vec<Provider>,
    /// `(fournisseur, modèle)` du `model` de tête.
    pub default: Option<(String, String)>,
}

impl Providers {
    pub fn get(&self, id: &str) -> Option<&Provider> {
        self.list.iter().find(|provider| provider.id == id)
    }
}

/// Une touche, telle que les outils la comparent : la casse d'une lettre est
/// déjà dans le caractère, donc `Maj` ne compte pas.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    code: KeyCode,
    ctrl: bool,
    alt: bool,
}

impl Key {
    pub fn new(key: KeyEvent) -> Key {
        let (ctrl, alt) = (key.modifiers.contains(KeyModifiers::CONTROL), key.modifiers.contains(KeyModifiers::ALT));
        // AltGr tient les deux : c'est un caractère, pas un raccourci.
        let held = !(ctrl && alt);
        Key { code: key.code, ctrl: ctrl && held, alt: alt && held }
    }

    fn event(self) -> KeyEvent {
        let mut modifiers = KeyModifiers::NONE;
        modifiers.set(KeyModifiers::CONTROL, self.ctrl);
        modifiers.set(KeyModifiers::ALT, self.alt);
        if let KeyCode::Char(c) = self.code
            && c.is_uppercase()
        {
            modifiers.insert(KeyModifiers::SHIFT);
        }
        KeyEvent::new(self.code, modifiers)
    }
}

/// Touches d'un outil. Une action redéfinie est traduite vers sa touche
/// d'origine : la répartition des touches reste celle de l'outil, et le
/// fichier de configuration n'a pas à la connaître.
#[derive(Debug, Default)]
pub struct Bindings {
    /// Touche frappée → touche d'origine de l'action qu'elle déclenche.
    moved: HashMap<Key, KeyEvent>,
    /// Touches d'origine dont l'action est partie ailleurs : elles ne font plus rien.
    freed: HashSet<Key>,
}

impl Bindings {
    /// `table` donne, pour chaque action de l'outil, sa touche d'origine ;
    /// `wanted` ce que l'utilisateur veut, avec l'écriture de chaque touche.
    /// Renvoie aussi ce qu'il y a à lui dire.
    fn new(table: &[(&str, &str)], wanted: HashMap<String, (KeyEvent, String)>) -> (Bindings, Vec<String>) {
        let mut keys = Bindings::default();
        let mut notes = Vec::new();
        // Par ordre d'action : deux actions sur une même touche se départagent
        // toujours de la même façon, et ce qu'on en dit ne change pas d'une fois sur l'autre.
        let mut wanted: Vec<(String, (KeyEvent, String))> = wanted.into_iter().collect();
        wanted.sort_by(|a, b| a.0.cmp(&b.0));
        let mut taken: HashMap<Key, String> = HashMap::new();
        for (action, (key, spelling)) in wanted {
            let Some(origin) = table.iter().find(|(name, _)| *name == action).and_then(|(_, key)| parse_key(key)) else {
                notes.push(format!("no action named {action}"));
                continue;
            };
            if let Some(first) = taken.get(&Key::new(key)) {
                notes.push(format!("{spelling} is already {first}, so {action} keeps its own key"));
                continue;
            }
            taken.insert(Key::new(key), action);
            keys.moved.insert(Key::new(key), origin);
            keys.freed.insert(Key::new(origin));
        }
        // Une touche d'origine reprise par une autre action garde un sens.
        keys.freed.retain(|key| !keys.moved.contains_key(key));
        (keys, notes)
    }

    /// La touche que l'outil doit lire à la place de celle-ci. Aucune quand la
    /// touche a perdu son action sans en recevoir d'autre.
    pub fn read(&self, key: KeyEvent) -> Option<KeyEvent> {
        let key = Key::new(key);
        match self.moved.get(&key) {
            Some(origin) => Some(*origin),
            None if self.freed.contains(&key) => None,
            None => Some(key.event()),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.moved.is_empty()
    }
}

/// Lit le nom d'une touche : un caractère, ou un nom, précédé au besoin de
/// `ctrl+` ou `alt+`. « a », « G », « ? », « ctrl+s », « shift+tab », « esc ».
pub fn parse_key(text: &str) -> Option<KeyEvent> {
    let mut modifiers = KeyModifiers::NONE;
    let mut rest = text.trim();
    loop {
        let lower = rest.to_ascii_lowercase();
        let found = ["ctrl+", "control+", "alt+", "meta+", "shift+"].into_iter().find(|prefix| lower.starts_with(prefix));
        let Some(prefix) = found else { break };
        modifiers.insert(match prefix.as_bytes()[0] {
            b'c' => KeyModifiers::CONTROL,
            b'a' | b'm' => KeyModifiers::ALT,
            _ => KeyModifiers::SHIFT,
        });
        rest = &rest[prefix.len()..];
    }
    let mut chars = rest.chars();
    let code = match (chars.next()?, chars.next()) {
        // Un caractère seul, quel qu'il soit : la casse est celle qu'on a écrite.
        (first, None) => KeyCode::Char(first),
        _ => match rest.to_ascii_lowercase().as_str() {
            "space" => KeyCode::Char(' '),
            "esc" | "escape" => KeyCode::Esc,
            "enter" | "return" => KeyCode::Enter,
            "tab" => KeyCode::Tab,
            "backtab" => KeyCode::BackTab,
            "backspace" => KeyCode::Backspace,
            "delete" | "del" => KeyCode::Delete,
            "insert" | "ins" => KeyCode::Insert,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "pageup" | "pgup" => KeyCode::PageUp,
            "pagedown" | "pgdn" | "pgdown" => KeyCode::PageDown,
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            other => match other.strip_prefix('f').and_then(|number| number.parse::<u8>().ok()) {
                Some(number @ 1..=12) => KeyCode::F(number),
                _ => return None,
            },
        },
    };
    // `shift+tab` est une touche à lui : le terminal l'envoie ainsi.
    if code == KeyCode::Tab && modifiers.contains(KeyModifiers::SHIFT) {
        return Some(KeyEvent::new(KeyCode::BackTab, modifiers));
    }
    Some(KeyEvent::new(code, modifiers))
}

/// Lit une couleur `#rrggbb` ou `#rgb`.
fn parse_color(text: &str) -> Option<u32> {
    let digits = text.trim().strip_prefix('#')?;
    match digits.len() {
        3 => {
            let short = u32::from_str_radix(digits, 16).ok()?;
            // Chaque chiffre vaut pour deux : `#abc` donne `#aabbcc`.
            let part = |at: u32| (short >> (at * 4)) & 0xF;
            Some((0..3).map(|at| (part(at) * 0x11) << (at * 8)).sum())
        }
        6 => u32::from_str_radix(digits, 16).ok(),
        _ => None,
    }
}

/// Ôte les commentaires `//` et `/* */` hors des chaînes, en gardant la place
/// de chaque caractère : les erreurs de JSON gardent leur ligne et leur colonne.
/// Le fichier tel que JSON l'accepte : les commentaires et les virgules de fin
/// en moins. C'est ce que les configurations d'opencode contiennent, et les
/// positions sont gardées pour que les erreurs désignent le bon endroit.
fn as_json(text: &str) -> String {
    without_trailing_commas(&without_comments(text))
}

/// Remplace par une espace les virgules que rien ne suit qu'une accolade ou un
/// crochet fermant. Les commentaires sont déjà devenus des espaces.
fn without_trailing_commas(text: &str) -> String {
    let mut out: Vec<char> = text.chars().collect();
    let (mut string, mut escaped) = (false, false);
    // La dernière virgule vue, tant que rien ne l'a suivie que des blancs.
    let mut pending: Option<usize> = None;
    for at in 0..out.len() {
        let c = out[at];
        if string {
            escaped = c == '\\' && !escaped;
            string = c != '"' || escaped;
            continue;
        }
        match c {
            ',' => pending = Some(at),
            '}' | ']' => {
                if let Some(comma) = pending.take() {
                    out[comma] = ' ';
                }
            }
            c if c.is_whitespace() => {}
            c => {
                string = c == '"';
                pending = None;
            }
        }
    }
    out.into_iter().collect()
}

fn without_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let (mut string, mut escaped) = (false, false);
    while let Some(c) = chars.next() {
        if string {
            out.push(c);
            escaped = c == '\\' && !escaped;
            string = c != '"' || escaped;
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                string = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                out.push_str("  ");
                chars.next();
                while chars.peek().is_some_and(|&c| c != '\n') {
                    out.push(' ');
                    chars.next();
                }
            }
            ('/', Some('*')) => {
                out.push_str("  ");
                chars.next();
                let mut star = false;
                for c in chars.by_ref() {
                    out.push(if c == '\n' { '\n' } else { ' ' });
                    if star && c == '/' {
                        break;
                    }
                    star = c == '*';
                }
            }
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names() {
        let key = |code, modifiers| Some(KeyEvent::new(code, modifiers));
        assert_eq!(parse_key("q"), key(KeyCode::Char('q'), KeyModifiers::NONE));
        assert_eq!(parse_key("G"), key(KeyCode::Char('G'), KeyModifiers::NONE));
        assert_eq!(parse_key("?"), key(KeyCode::Char('?'), KeyModifiers::NONE));
        assert_eq!(parse_key(" ctrl+s "), key(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert_eq!(parse_key("Alt+Left"), key(KeyCode::Left, KeyModifiers::ALT));
        assert_eq!(parse_key("space"), key(KeyCode::Char(' '), KeyModifiers::NONE));
        assert_eq!(parse_key("F5"), key(KeyCode::F(5), KeyModifiers::NONE));
        assert_eq!(parse_key("shift+tab"), key(KeyCode::BackTab, KeyModifiers::SHIFT));
        assert_eq!(parse_key("pgdn"), key(KeyCode::PageDown, KeyModifiers::NONE));
        assert_eq!(parse_key(""), None);
        assert_eq!(parse_key("f20"), None);
        assert_eq!(parse_key("nope"), None);
    }

    #[test]
    fn colors() {
        assert_eq!(parse_color("#6A9955"), Some(0x6A9955));
        assert_eq!(parse_color(" #abc "), Some(0xAABBCC));
        assert_eq!(parse_color("#000"), Some(0));
        assert_eq!(parse_color("6A9955"), None);
        assert_eq!(parse_color("#12345"), None);
        assert_eq!(parse_color("#gggggg"), None);
    }

    #[test]
    fn comments_leave_the_json_in_place() {
        let text = "{\n  // le raccourci\n  \"wrap\": \"w\", /* et */ \"help\": \"a // b\"\n}";
        let clean = as_json(text);
        assert_eq!(clean.lines().count(), text.lines().count());
        assert!(clean.lines().zip(text.lines()).all(|(a, b)| a.chars().count() == b.chars().count()));
        let value: Value = serde_json::from_str(&clean).unwrap();
        assert_eq!(value["wrap"], "w");
        assert_eq!(value["help"], "a // b");
    }

    /// Écrit les fichiers donnés dans un dossier à part, et lit la configuration.
    fn read(name: &str, files: &[(&str, &str)]) -> Config {
        let dir = std::env::temp_dir().join(format!("gitt-config-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (file, text) in files {
            std::fs::write(dir.join(file), text).unwrap();
        }
        let config = Config::read(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        config
    }

    /// Ce que les configurations d'opencode contiennent vraiment : des
    /// commentaires, et des virgules que rien ne suit.
    #[test]
    fn trailing_commas_are_allowed() {
        let text = "{ \"a\": [1, 2,], \"b\": { \"c\": 3, }, }";
        assert_eq!(as_json(text), "{ \"a\": [1, 2 ], \"b\": { \"c\": 3  }  }");
        assert!(serde_json::from_str::<Value>(&as_json(text)).is_ok());
        // Une virgule entre deux valeurs reste, et une virgule dans un texte aussi.
        let text = "{ \"a\": [1, 2], \"b\": \"x,}\" }";
        assert_eq!(as_json(text), text);
        // Virgule, commentaire, puis l'accolade : la virgule tombe quand même.
        let text = "{ \"a\": 1, // fini\n}";
        assert!(serde_json::from_str::<Value>(&as_json(text)).is_ok(), "{}", as_json(text));
    }

    /// Les tables par défaut n'ont ni deux actions sur la même touche, ni deux
    /// fois le même nom : sans quoi une configuration ne pourrait pas les
    /// désigner, et le conflit se réglerait dans l'ordre alphabétique.
    #[test]
    fn every_action_has_its_own_key() {
        for tool in Tool::ALL {
            let (mut keys, mut names) = (HashSet::new(), HashSet::new());
            for (name, spelling) in tool.bindings() {
                let key = parse_key(spelling).unwrap_or_else(|| panic!("{spelling} se lit"));
                assert!(keys.insert(Key::new(key)), "{tool:?} : {spelling} sert deux fois");
                assert!(names.insert(*name), "{tool:?} : {name} est nommé deux fois");
            }
        }
    }

    #[test]
    fn no_file_is_no_configuration() {
        let config = read("empty", &[]);
        assert!(config.notes.is_empty() && config.theme.is_empty() && config.providers.list.is_empty());
        assert_eq!(config.keys(Tool::Log).read(parse_key("z").unwrap()), parse_key("z"));
    }

    #[test]
    fn shortcuts_of_one_tool_and_of_all() {
        let config = read(
            "keys",
            &[(
                "keys.json",
                r#"{
                    // « w » replie les lignes, comme avant que z ne le fasse
                    "all": { "wrap": "w", "help": "F1" },
                    "gitmerge": { "keep": "ctrl+k" },
                    "gitlog": { "help": "ctrl+h" }
                }"#,
            )],
        );
        assert!(config.notes.is_empty(), "{:?}", config.notes);
        let log = config.keys(Tool::Log);
        assert_eq!(log.read(parse_key("w").unwrap()), parse_key("z"));
        assert_eq!(log.read(parse_key("z").unwrap()), None);
        // La section de l'outil l'emporte sur « all ».
        assert_eq!(log.read(parse_key("ctrl+h").unwrap()), parse_key("?"));
        assert_eq!(log.read(parse_key("F1").unwrap()), parse_key("F1"), "« help » est ailleurs pour gitlog");
        // gitchange partage la table de gitlog, et reçoit donc « all » aussi.
        assert_eq!(config.keys(Tool::Changes).read(parse_key("F1").unwrap()), parse_key("?"));
        let merge = config.keys(Tool::Merge);
        assert_eq!(merge.read(parse_key("ctrl+k").unwrap()), parse_key("space"));
        assert_eq!(merge.read(parse_key("w").unwrap()), parse_key("z"));
    }

    #[test]
    fn what_cannot_be_read_is_told_and_skipped() {
        let config = read(
            "notes",
            &[
                ("keys.json", r#"{ "gitlog": { "fly": "f", "wrap": "nope" }, "gitnope": { "quit": "x" } }"#),
                ("theme.json", r##"{ "comment": "6A9955", "keyword": "#abc" }"##),
                ("providers.json", r#"{ "model": "lonely" }"#),
            ],
        );
        assert_eq!(config.theme, [("keyword".to_string(), 0xAABBCC)]);
        assert!(config.providers.default.is_none());
        let notes = config.notes.join(" · ");
        for expected in ["keys.json: gitlog: no action named fly", "keys.json: gitlog.wrap", "keys.json: no tool named gitnope", "theme.json: comment", "providers.json: model"] {
            assert!(notes.contains(expected), "« {expected} » absent de : {notes}");
        }
        // Ce qui est lisible passe quand même.
        assert_eq!(config.keys(Tool::Log).read(parse_key("f").unwrap()), parse_key("f"));
    }

    #[test]
    fn a_broken_file_leaves_the_others_alone() {
        let config = read("broken", &[("keys.json", "{ oops"), ("theme.json", r##"{ "comment": "#fff" }"##)]);
        assert_eq!(config.theme.len(), 1);
        assert_eq!(config.notes.len(), 1);
        assert!(config.notes[0].starts_with("keys.json: "), "{:?}", config.notes);
    }

    #[test]
    fn the_folder_follows_the_system() {
        // Le dossier nommé l'emporte sur tout.
        unsafe { std::env::set_var("GITT_CONFIG", "/tmp/gitt-elsewhere") };
        assert_eq!(dir(), Some(PathBuf::from("/tmp/gitt-elsewhere")));
        unsafe { std::env::remove_var("GITT_CONFIG") };
        let chosen = dir().expect("un dossier de configuration");
        assert!(chosen.ends_with(FOLDER) && chosen.is_absolute(), "{chosen:?}");
        if !cfg!(windows) {
            // Sans XDG_CONFIG_HOME, c'est .config sous le dossier de l'utilisateur.
            let home = PathBuf::from(std::env::var_os("HOME").expect("HOME"));
            let xdg = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
            let expected = xdg.unwrap_or_else(|| home.join(".config")).join(FOLDER);
            assert_eq!(chosen, expected);
        }
    }

    #[test]
    fn providers_in_the_format_of_opencode() {
        let config = read(
            "providers",
            &[(
                "providers.json",
                r#"{
                    "$schema": "https://opencode.ai/config.json",
                    "provider": {
                        "lmstudio": {
                            "npm": "@ai-sdk/openai-compatible",
                            "name": "LM Studio",
                            "options": { "baseURL": "http://127.0.0.1:1222/v1" },
                            "models": { "deepseek-r1-0528-qwen3-8b": { "name": "DeepSeek R1" }, "qwen3": {} }
                        },
                        "anthropic": { "options": { "apiKey": "{env:ANTHROPIC_API_KEY}" } }
                    },
                    "model": "lmstudio/deepseek-r1-0528-qwen3-8b"
                }"#,
            )],
        );
        assert!(config.notes.is_empty(), "{:?}", config.notes);
        assert_eq!(config.providers.default, Some(("lmstudio".to_string(), "deepseek-r1-0528-qwen3-8b".to_string())));
        let lmstudio = config.providers.get("lmstudio").expect("le fournisseur");
        assert_eq!(lmstudio.name, "LM Studio");
        assert_eq!(lmstudio.base_url.as_deref(), Some("http://127.0.0.1:1222/v1"));
        assert_eq!(lmstudio.npm.as_deref(), Some("@ai-sdk/openai-compatible"));
        // Un modèle sans nom porte le sien ; les modèles gardent l'ordre du fichier.
        assert_eq!(lmstudio.models.iter().map(|model| model.name.as_str()).collect::<Vec<_>>(), ["DeepSeek R1", "qwen3"]);
        // Un fournisseur sans nom ni modèle tient quand même, avec sa clé.
        let anthropic = config.providers.get("anthropic").expect("le fournisseur");
        assert_eq!(anthropic.name, "anthropic");
        assert_eq!(anthropic.api_key, Some(Secret::Env("ANTHROPIC_API_KEY".to_string())));
        assert!(anthropic.models.is_empty() && anthropic.base_url.is_none());
        // Sans clé dans le fichier, c'est la variable d'usage qui est attendue.
        assert_eq!(lmstudio.api_key, None);
        assert_eq!(lmstudio.key(), Secret::Env("LMSTUDIO_API_KEY".to_string()));
    }

    /// La variable `GITT_CONFIG` est posée dans tous les environnements de test,
    /// et `PATH` ne manque jamais : deux variables sûres pour les lectures.
    #[test]
    fn a_key_read_from_the_environment() {
        assert_eq!(Secret::parse("{env:MA_CLE}"), Secret::Env("MA_CLE".to_string()));
        assert_eq!(Secret::parse("{file:/tmp/ma-cle}"), Secret::File("/tmp/ma-cle".to_string()));
        assert_eq!(Secret::parse("sk-une-vraie-cle"), Secret::Text("sk-une-vraie-cle".to_string()));
        // Une variable absente, ou vide, dit laquelle manque sans inventer de clé.
        let missing = Secret::Env("GITT_PAS_DE_VARIABLE_ICI".to_string());
        assert_eq!(missing.read(), Err("$GITT_PAS_DE_VARIABLE_ICI is not set".to_string()));
        assert_eq!(missing.source(), "$GITT_PAS_DE_VARIABLE_ICI");
        assert!(Secret::Env("PATH".to_string()).read().is_ok_and(|path| !path.is_empty()));
        // Un texte peut mêler une variable au reste.
        assert!(Secret::Text("Bearer {env:PATH}".to_string()).read().is_ok_and(|key| key.starts_with("Bearer /")));
        assert_eq!(Secret::Text("{autre:chose}".to_string()).read(), Ok("{autre:chose}".to_string()));
        // La clé elle-même ne doit jamais sortir dans une trace.
        assert_eq!(format!("{:?}", Secret::Text("sk-une-vraie-cle".to_string())), "Text(hidden)");
    }

    #[test]
    fn a_key_read_from_a_file() {
        let path = std::env::temp_dir().join(format!("gitt-key-{}", std::process::id()));
        std::fs::write(&path, "sk-une-vraie-cle\n").unwrap();
        let text = path.display().to_string();
        let secret = Secret::File(text.clone());
        assert_eq!(secret.read(), Ok("sk-une-vraie-cle".to_string()));
        assert_eq!(secret.source(), text);
        std::fs::remove_file(&path).unwrap();
        assert!(secret.read().is_err());
        // `~` vaut le dossier de l'utilisateur.
        let home = std::env::var("HOME").expect("HOME");
        assert_eq!(super::home("~/.keys/anthropic"), PathBuf::from(format!("{home}/.keys/anthropic")));
        assert_eq!(super::home("/etc/keys"), PathBuf::from("/etc/keys"));
    }

    /// Une URL peut elle aussi venir de l'environnement ; si la variable manque,
    /// le texte est gardé tel quel et la ligne est signalée.
    #[test]
    fn an_address_read_from_the_environment() {
        let config = read(
            "url",
            &[(
                "providers.json",
                r#"{ "provider": { "maison": { "options": { "baseURL": "http://{env:GITT_PAS_D_HOTE}/v1" } } } }"#,
            )],
        );
        let maison = config.providers.get("maison").expect("le fournisseur");
        assert_eq!(maison.base_url.as_deref(), Some("http://{env:GITT_PAS_D_HOTE}/v1"));
        assert_eq!(config.notes, ["providers.json: provider.maison.options.baseURL: $GITT_PAS_D_HOTE is not set"]);
    }

    /// Une table de raccourcis pour les tests : deux actions, deux touches.
    const TABLE: &[(&str, &str)] = &[("wrap", "z"), ("help", "?"), ("quit", "q")];

    fn press(keys: &Bindings, text: &str) -> Option<KeyEvent> {
        keys.read(parse_key(text).unwrap())
    }

    /// Ce que l'utilisateur veut : l'action et l'écriture de sa touche.
    fn want(bindings: &[(&str, &str)]) -> HashMap<String, (KeyEvent, String)> {
        bindings.iter().map(|(action, key)| (action.to_string(), (parse_key(key).unwrap(), key.to_string()))).collect()
    }

    #[test]
    fn two_actions_on_one_key_keep_the_first() {
        let (keys, notes) = Bindings::new(TABLE, want(&[("wrap", "F1"), ("help", "F1")]));
        assert_eq!(notes, ["F1 is already help, so wrap keeps its own key"]);
        // La première par ordre alphabétique l'emporte, et l'autre garde la sienne.
        assert_eq!(press(&keys, "F1"), parse_key("?"));
        assert_eq!(press(&keys, "z"), parse_key("z"));
        assert_eq!(press(&keys, "?"), None);
    }

    #[test]
    fn a_moved_shortcut_reads_as_the_original() {
        let (keys, notes) = Bindings::new(TABLE, want(&[("wrap", "w")]));
        assert!(notes.is_empty());
        // La touche voulue déclenche l'action, celle d'origine ne fait plus rien.
        assert_eq!(press(&keys, "w"), parse_key("z"));
        assert_eq!(press(&keys, "z"), None);
        // Les autres touches passent telles quelles.
        assert_eq!(press(&keys, "?"), parse_key("?"));
        assert_eq!(press(&keys, "j"), parse_key("j"));
    }

    #[test]
    fn two_shortcuts_can_trade_their_keys() {
        let (keys, _) = Bindings::new(TABLE, want(&[("wrap", "?"), ("help", "z")]));
        assert_eq!(press(&keys, "?"), parse_key("z"));
        assert_eq!(press(&keys, "z"), parse_key("?"));
        assert!(keys.freed.is_empty(), "aucune touche n'est perdue");
    }

    #[test]
    fn an_unknown_action_is_told_and_changes_nothing() {
        let (keys, notes) = Bindings::new(TABLE, want(&[("fly", "f")]));
        assert_eq!(notes, ["no action named fly"]);
        assert!(keys.is_empty());
        assert_eq!(press(&keys, "f"), parse_key("f"));
    }

    #[test]
    fn a_shortcut_on_a_held_key() {
        let (keys, _) = Bindings::new(TABLE, want(&[("quit", "ctrl+q")]));
        assert_eq!(press(&keys, "ctrl+q"), parse_key("q"));
        assert_eq!(press(&keys, "q"), None);
        // Ctrl et Alt ensemble sont AltGr : un caractère, que rien ne déplace.
        let altgr = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL | KeyModifiers::ALT);
        assert_eq!(keys.read(altgr), None, "« q » a perdu son action");
    }
}
