//! Un appel au modèle. La suite ne dépend d'aucun client HTTP : l'appel passe
//! par `curl`, présent sur les trois systèmes (Windows 10 et suivants le
//! livrent), qui honore `HTTPS_PROXY` et les autorités de certification du
//! système — ce qu'il faut derrière un proxy d'entreprise.
//!
//! Deux dialectes suffisent à joindre presque tout : celui d'OpenAI, que les
//! serveurs compatibles parlent (LM Studio, Ollama, vLLM, OpenRouter…), et
//! celui d'Anthropic.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};

use crate::ai::stream::{Piece, Reader};
use crate::kit::config::{Provider, Secret, config};

/// Secondes accordées pour joindre le serveur.
const CONNECT: u32 = 20;

/// Secondes de silence au bout desquelles un appel est tenu pour mort. Il n'y a
/// pas de durée limite à une réponse : un modèle qui réfléchit prend le temps
/// qu'il lui faut, et tant que des morceaux arrivent il travaille. Le délai est
/// large pour le serveur qui répond d'un bloc et ne dit rien d'ici là.
const STALL: u32 = 300;

/// Dialecte de l'API du fournisseur.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wire {
    /// `POST /chat/completions`, et les outils en `tool_calls`.
    OpenAi,
    /// `POST /messages`, et les outils en `tool_use`.
    Anthropic,
}

/// Le modèle à qui l'on demande, tel que la configuration le décrit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    /// Fournisseur et modèle, pour le dire à l'écran.
    pub provider: String,
    pub name: String,
    pub url: String,
    pub key: Secret,
    pub wire: Wire,
    /// Ce que la configuration ajoute à la requête : `temperature`, `top_p`, et
    /// ce que le serveur attend en propre — le `chat_template_kwargs` d'un vLLM,
    /// par exemple, dont dépend le mode de réflexion.
    pub options: Map<String, Value>,
    /// En-têtes exigés en plus de la clé, par un portail d'entreprise.
    pub headers: Vec<(String, String)>,
    /// Jetons accordés à la réponse.
    pub output: Option<u64>,
    /// Champ où ce modèle attend de retrouver son raisonnement des tours passés.
    pub interleaved: Option<String>,
}

impl Model {
    /// Le modèle de tête de `providers.json`, ou ce qui manque pour l'avoir.
    pub fn from_config() -> Result<Model, String> {
        let providers = &config().providers;
        let Some((id, name)) = providers.default.clone() else {
            return Err("no model configured: set \"model\" in providers.json (gitlog --help)".to_string());
        };
        let provider = providers.get(&id).cloned().unwrap_or_else(|| Provider::named(&id));
        Model::of(&provider, &name)
    }

    /// Ce qu'il faut pour appeler un fournisseur : son dialecte, son adresse.
    /// Les deux fournisseurs qu'on connaît ont la leur ; les autres la donnent.
    pub fn of(provider: &Provider, name: &str) -> Result<Model, String> {
        let anthropic = provider.id == "anthropic" || provider.npm.as_deref().is_some_and(|npm| npm.contains("anthropic"));
        let wire = if anthropic { Wire::Anthropic } else { Wire::OpenAi };
        let base = match (provider.base_url.as_deref(), provider.id.as_str()) {
            (Some(url), _) => url.trim_end_matches('/').to_string(),
            (None, "anthropic") => "https://api.anthropic.com/v1".to_string(),
            (None, "openai") => "https://api.openai.com/v1".to_string(),
            (None, id) => return Err(format!("provider.{id} has no options.baseURL in providers.json")),
        };
        let path = match wire {
            Wire::OpenAi => "/chat/completions",
            Wire::Anthropic => "/messages",
        };
        let declared = provider.model(name);
        Ok(Model {
            provider: provider.id.clone(),
            name: name.to_string(),
            url: format!("{base}{path}"),
            key: provider.key(),
            wire,
            options: declared.map(|model| model.options.clone()).unwrap_or_default(),
            headers: provider.headers.clone(),
            output: declared.and_then(|model| model.output),
            interleaved: declared.and_then(|model| model.interleaved.clone()),
        })
    }

    /// Ce qui s'affiche : `fournisseur/modèle`.
    pub fn label(&self) -> String {
        format!("{}/{}", self.provider, self.name)
    }
}

/// Un appel d'outil demandé par le modèle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub id: String,
    pub name: String,
    pub args: Value,
}

/// Un tour de la conversation, dit une fois pour les deux dialectes.
#[derive(Clone, Debug)]
pub enum Turn {
    /// Ce que nous demandons.
    Ask(String),
    /// Ce que le modèle a répondu : son texte, les outils qu'il appelle, et ce
    /// qu'il s'était dit avant — rendu au tour suivant au modèle qui le relit.
    Model { text: String, calls: Vec<Call>, thinking: String },
    /// Ce qu'un outil a rendu.
    Result { id: String, text: String },
}

/// La réponse du modèle : ce qu'il dit, ce qu'il veut appeler, et de quoi
/// comprendre un tour qui tourne court — ce qu'il s'est dit, pourquoi il s'est
/// arrêté, ce que cela a coûté.
#[derive(Clone, Debug, Default)]
pub struct Said {
    pub text: String,
    pub calls: Vec<Call>,
    pub thinking: String,
    pub stop: Stop,
    pub usage: Usage,
}

/// Pourquoi le modèle s'est arrêté d'écrire.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Stop {
    /// Il avait fini.
    End,
    /// Il attend le résultat de ses outils.
    Tools,
    /// La limite de jetons l'a coupé : ce qu'il écrivait est perdu.
    Length,
    /// Autre chose, dit par le fournisseur : un refus, un filtre.
    Other(String),
    /// Le fournisseur n'a rien dit.
    #[default]
    Unknown,
}

impl Stop {
    /// La raison d'un fournisseur, dans nos mots.
    pub fn of(wire: Wire, reason: Option<&str>) -> Stop {
        match (wire, reason) {
            (_, None) => Stop::Unknown,
            (Wire::OpenAi, Some("stop")) | (Wire::Anthropic, Some("end_turn" | "stop_sequence")) => Stop::End,
            (Wire::OpenAi, Some("tool_calls" | "function_call")) | (Wire::Anthropic, Some("tool_use")) => Stop::Tools,
            (Wire::OpenAi, Some("length")) | (Wire::Anthropic, Some("max_tokens")) => Stop::Length,
            (_, Some(other)) => Stop::Other(other.to_string()),
        }
    }

    /// Ce qui s'en dit dans le journal.
    pub fn told(&self) -> &str {
        match self {
            Stop::End => "finished",
            Stop::Tools => "waits for its tools",
            Stop::Length => "cut at the token limit",
            Stop::Other(reason) => reason,
            Stop::Unknown => "no reason given",
        }
    }
}

/// Jetons d'un aller-retour : ce qu'on a envoyé, ce qu'il a écrit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
}

impl Usage {
    pub(super) fn openai(usage: &Value) -> Usage {
        let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
        Usage { input: count("prompt_tokens"), output: count("completion_tokens") }
    }
}

/// De quoi interrompre un appel en cours : le processus qui le porte, partagé
/// avec qui peut y renoncer. Sans cela renoncer ne ferait que cesser d'écouter,
/// et le serveur continuerait d'écrire pour personne.
#[derive(Clone, Default)]
pub struct Cancel {
    child: Arc<Mutex<Option<Child>>>,
    stopped: Arc<AtomicBool>,
}

impl Cancel {
    /// Arrête l'appel en cours, et tous ceux qui suivraient.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        if let Ok(mut child) = self.child.lock()
            && let Some(child) = child.as_mut()
        {
            let _ = child.kill();
        }
    }

    pub fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
}

/// Un outil offert au modèle : son nom, à quoi il sert, et ses paramètres en
/// JSON Schema.
pub struct Offer {
    pub name: &'static str,
    pub about: &'static str,
    pub params: Value,
}

/// Demande une réponse au modèle, et rend à mesure ce qu'il produit. L'erreur
/// est un message à montrer tel quel.
pub fn send(model: &Model, system: &str, turns: &[Turn], offers: &[Offer], cancel: &Cancel, hear: &mut dyn FnMut(Piece)) -> Result<Said, String> {
    let key = model.key.read().map_err(|why| format!("the API key is missing: {why}"))?;
    let body = match model.wire {
        Wire::OpenAi => openai_body(model, system, turns, offers),
        Wire::Anthropic => anthropic_body(model, system, turns, offers),
    };
    post(model, &key, &body, cancel, hear)
}

/// L'appel lui-même. Les options passent par l'entrée de `curl` : la clé n'est
/// donc jamais dans la ligne de commande, où tout le système la lirait. La
/// réponse se lit ligne à ligne, à mesure qu'elle arrive.
fn post(model: &Model, key: &str, body: &Value, cancel: &Cancel, hear: &mut dyn FnMut(Piece)) -> Result<Said, String> {
    let mut options = String::new();
    let mut option = |name: &str, value: &str| {
        let value = value.replace('\\', "\\\\").replace('"', "\\\"");
        options.push_str(&format!("{name} = \"{value}\"\n"));
    };
    option("url", &model.url);
    option("header", "content-type: application/json");
    for (name, value) in &model.headers {
        option("header", &format!("{name}: {value}"));
    }
    match model.wire {
        Wire::OpenAi => option("header", &format!("authorization: Bearer {key}")),
        Wire::Anthropic => {
            option("header", &format!("x-api-key: {key}"));
            option("header", "anthropic-version: 2023-06-01");
        }
    }
    // Pas de durée limite, mais un silence trop long vaut une panne.
    options.push_str(&format!("connect-timeout = {CONNECT}\nspeed-limit = 1\nspeed-time = {STALL}\nno-buffer\nsilent\nshow-error\n"));
    // Le corps par l'entrée aussi : une ligne de commande a une taille limitée.
    options.push_str(&format!("data-binary = \"{}\"\n", escape(&body.to_string())));

    if cancel.stopped() {
        return Err("given up".to_string());
    }
    let mut child = Command::new("curl")
        .args(["--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|why| format!("curl is needed to reach the model, and could not be run: {why}"))?;
    child.stdin.take().expect("l'entrée de curl").write_all(options.as_bytes()).map_err(|why| why.to_string())?;
    let out = child.stdout.take().expect("la sortie de curl");
    let mut errors = child.stderr.take().expect("les erreurs de curl");
    // Le processus se partage : qui renonce peut l'arrêter pendant qu'on lit.
    *cancel.child.lock().map_err(|_| "the call could not be started".to_string())? = Some(child);

    let mut reader = Reader::new(model.wire);
    let mut lines = BufReader::new(out);
    let mut line = Vec::new();
    let mut failed = None;
    loop {
        line.clear();
        match lines.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if let Err(why) = reader.line(&String::from_utf8_lossy(&line), hear) {
                    failed = Some(why);
                    break;
                }
            }
        }
    }
    // La lecture est finie, ou l'erreur est dite : le processus n'a plus à vivre.
    let child = cancel.child.lock().ok().and_then(|mut child| child.take());
    let status = child.and_then(|mut child| {
        if failed.is_some() {
            let _ = child.kill();
        }
        child.wait().ok()
    });
    if cancel.stopped() {
        return Err("given up".to_string());
    }
    if let Some(why) = failed {
        return Err(why);
    }
    let mut told = String::new();
    let _ = errors.read_to_string(&mut told);
    let told = told.trim().trim_start_matches("curl: ").to_string();
    match status.and_then(|status| status.code()) {
        Some(0) => {}
        // Ce que `curl` dit de ses pannes, en clair pour les plus courantes.
        Some(28) => return Err(format!("the server went silent: nothing for {STALL} seconds, or no connection after {CONNECT}")),
        Some(6 | 7) => return Err(format!("the server could not be reached: {told}")),
        _ if !told.is_empty() => return Err(told),
        _ => return Err(format!("the call to {} failed", model.url)),
    }
    reader.finish().map_err(|why| match why.is_empty() {
        true => format!("{} said nothing", model.url),
        false => why,
    })
}

/// Échappe un texte pour le fichier d'options de `curl`, sauts de ligne compris.
pub(super) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    for letter in text.chars() {
        match letter {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(letter),
        }
    }
    out
}

/// Ajoute à la requête ce que la configuration déclare, et qui a le dernier mot
/// sur ce qu'on met par défaut. Ce qui porte la conversation, en revanche, ne se
/// remplace pas : sans messages ni outils, il n'y a rien à demander.
pub(super) fn with_options(mut body: Value, model: &Model) -> Value {
    let kept = ["model", "messages", "tools", "system"];
    for (key, value) in &model.options {
        if !kept.contains(&key.as_str()) {
            body[key] = value.clone();
        }
    }
    // Qui refuse le flux dans sa configuration ne peut pas en garder les
    // options : un serveur les rejette quand la réponse vient d'un bloc.
    if body["stream"] != json!(true)
        && let Some(body) = body.as_object_mut()
    {
        body.remove("stream_options");
    }
    body
}

pub(super) fn openai_body(model: &Model, system: &str, turns: &[Turn], offers: &[Offer]) -> Value {
    let mut messages = vec![json!({ "role": "system", "content": system })];
    for turn in turns {
        messages.push(match turn {
            Turn::Ask(text) => json!({ "role": "user", "content": text }),
            Turn::Model { text, calls, thinking } => {
                let mut message = json!({
                    "role": "assistant",
                    "content": text,
                    "tool_calls": calls.iter().map(|call| json!({
                        "id": call.id,
                        "type": "function",
                        "function": { "name": call.name, "arguments": call.args.to_string() },
                    })).collect::<Vec<_>>(),
                });
                // Le modèle qui relit son raisonnement le retrouve dans le
                // champ que sa configuration nomme.
                if let Some(field) = model.interleaved.as_deref().filter(|_| !thinking.is_empty()) {
                    message[field] = json!(thinking);
                }
                message
            }
            Turn::Result { id, text } => json!({ "role": "tool", "tool_call_id": id, "content": text }),
        });
    }
    let tools: Vec<Value> = offers
        .iter()
        .map(|offer| json!({ "type": "function", "function": { "name": offer.name, "description": offer.about, "parameters": offer.params } }))
        .collect();
    with_options(
        json!({
            "model": model.name,
            "messages": messages,
            "tools": tools,
            "tool_choice": "auto",
            "temperature": 0,
            "stream": true,
            "stream_options": { "include_usage": true },
        }),
        model,
    )
}

pub(super) fn openai_said(value: &Value) -> Option<Said> {
    let message = value.pointer("/choices/0/message")?;
    let text = message.get("content").and_then(Value::as_str).unwrap_or_default().to_string();
    let thinking = ["reasoning_content", "reasoning"].iter().find_map(|key| message.get(key).and_then(Value::as_str)).unwrap_or_default().to_string();
    let stop = Stop::of(Wire::OpenAi, value.pointer("/choices/0/finish_reason").and_then(Value::as_str));
    let usage = value.get("usage").map(Usage::openai).unwrap_or_default();
    let calls = message
        .get("tool_calls")
        .and_then(Value::as_array)
        .map(|calls| {
            calls
                .iter()
                .filter_map(|call| {
                    let name = call.pointer("/function/name")?.as_str()?.to_string();
                    let args = call.pointer("/function/arguments").map_or(Value::Null, Value::clone);
                    // Les arguments arrivent en texte : du JSON dans du JSON.
                    let args = match args.as_str() {
                        Some(text) => serde_json::from_str(text).unwrap_or(Value::Null),
                        None => args,
                    };
                    let id = call.get("id").and_then(Value::as_str).unwrap_or(&name).to_string();
                    Some(Call { id, name, args })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(Said { text, calls, thinking, stop, usage })
}

pub(super) fn anthropic_body(model: &Model, system: &str, turns: &[Turn], offers: &[Offer]) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    for turn in turns {
        match turn {
            Turn::Ask(text) => messages.push(json!({ "role": "user", "content": [{ "type": "text", "text": text }] })),
            Turn::Model { text, calls, .. } => {
                let mut content = Vec::new();
                if !text.is_empty() {
                    content.push(json!({ "type": "text", "text": text }));
                }
                for call in calls {
                    content.push(json!({ "type": "tool_use", "id": call.id, "name": call.name, "input": call.args }));
                }
                messages.push(json!({ "role": "assistant", "content": content }));
            }
            // Les résultats d'outils se suivent dans un seul message.
            Turn::Result { id, text } => {
                let result = json!({ "type": "tool_result", "tool_use_id": id, "content": text });
                match messages.last_mut().filter(|last| last["role"] == "user" && last["content"][0]["type"] == "tool_result") {
                    Some(last) => last["content"].as_array_mut().expect("un tableau").push(result),
                    None => messages.push(json!({ "role": "user", "content": [result] })),
                }
            }
        }
    }
    let tools: Vec<Value> = offers
        .iter()
        .map(|offer| json!({ "name": offer.name, "description": offer.about, "input_schema": offer.params }))
        .collect();
    let room = model.output.unwrap_or(8192);
    with_options(
        json!({ "model": model.name, "max_tokens": room, "system": system, "messages": messages, "tools": tools, "temperature": 0, "stream": true }),
        model,
    )
}

pub(super) fn anthropic_said(value: &Value) -> Option<Said> {
    let content = value.get("content")?.as_array()?;
    let count = |key: &str| value.pointer(&format!("/usage/{key}")).and_then(Value::as_u64).unwrap_or(0);
    let mut said = Said {
        stop: Stop::of(Wire::Anthropic, value.get("stop_reason").and_then(Value::as_str)),
        usage: Usage { input: count("input_tokens"), output: count("output_tokens") },
        ..Said::default()
    };
    for part in content {
        match part.get("type").and_then(Value::as_str) {
            Some("text") => said.text.push_str(part.get("text").and_then(Value::as_str).unwrap_or_default()),
            Some("thinking") => said.thinking.push_str(part.get("thinking").and_then(Value::as_str).unwrap_or_default()),
            Some("tool_use") => {
                let name = part.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
                let id = part.get("id").and_then(Value::as_str).unwrap_or(&name).to_string();
                said.calls.push(Call { id, name, args: part.get("input").map_or(Value::Null, Value::clone) });
            }
            _ => {}
        }
    }
    Some(said)
}
