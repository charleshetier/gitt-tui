//! Un appel au modèle. La suite ne dépend d'aucun client HTTP : l'appel passe
//! par `curl`, présent sur les trois systèmes (Windows 10 et suivants le
//! livrent), qui honore `HTTPS_PROXY` et les autorités de certification du
//! système — ce qu'il faut derrière un proxy d'entreprise.
//!
//! Deux dialectes suffisent à joindre presque tout : celui d'OpenAI, que les
//! serveurs compatibles parlent (LM Studio, Ollama, vLLM, OpenRouter…), et
//! celui d'Anthropic.

use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{Map, Value, json};

use crate::kit::config::{Provider, Secret, config};

/// Temps accordé à un appel, en secondes.
const TIMEOUT: u32 = 120;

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
    /// Ce que le modèle a répondu : son texte, et les outils qu'il appelle.
    Model { text: String, calls: Vec<Call> },
    /// Ce qu'un outil a rendu.
    Result { id: String, text: String },
}

/// La réponse du modèle : ce qu'il dit, et ce qu'il veut appeler.
#[derive(Clone, Debug, Default)]
pub struct Said {
    pub text: String,
    pub calls: Vec<Call>,
}

/// Un outil offert au modèle : son nom, à quoi il sert, et ses paramètres en
/// JSON Schema.
pub struct Offer {
    pub name: &'static str,
    pub about: &'static str,
    pub params: Value,
}

/// Demande une réponse au modèle. L'erreur est un message à montrer tel quel.
pub fn send(model: &Model, system: &str, turns: &[Turn], offers: &[Offer]) -> Result<Said, String> {
    let key = model.key.read().map_err(|why| format!("the API key is missing: {why}"))?;
    let body = match model.wire {
        Wire::OpenAi => openai_body(model, system, turns, offers),
        Wire::Anthropic => anthropic_body(model, system, turns, offers),
    };
    let answer = post(&model.url, &key, model.wire, &model.headers, &body)?;
    let value: Value = serde_json::from_str(&answer).map_err(|_| short("the answer is not JSON", &answer))?;
    // Une erreur du fournisseur arrive en JSON : on montre ce qu'il en dit.
    if let Some(message) = value.pointer("/error/message").and_then(Value::as_str) {
        return Err(message.to_string());
    }
    match model.wire {
        Wire::OpenAi => openai_said(&value),
        Wire::Anthropic => anthropic_said(&value),
    }
    .ok_or_else(|| short("the answer has no message", &answer))
}

/// Un début de texte, pour une erreur lisible.
fn short(what: &str, text: &str) -> String {
    let start: String = text.trim().chars().take(140).collect();
    match start.is_empty() {
        true => what.to_string(),
        false => format!("{what}: {start}"),
    }
}

/// L'appel lui-même. Les options passent par l'entrée de `curl` : la clé n'est
/// donc jamais dans la ligne de commande, où tout le système la lirait.
fn post(url: &str, key: &str, wire: Wire, headers: &[(String, String)], body: &Value) -> Result<String, String> {
    let mut options = String::new();
    let mut option = |name: &str, value: &str| {
        let value = value.replace('\\', "\\\\").replace('"', "\\\"");
        options.push_str(&format!("{name} = \"{value}\"\n"));
    };
    option("url", url);
    option("header", "content-type: application/json");
    for (name, value) in headers {
        option("header", &format!("{name}: {value}"));
    }
    match wire {
        Wire::OpenAi => option("header", &format!("authorization: Bearer {key}")),
        Wire::Anthropic => {
            option("header", &format!("x-api-key: {key}"));
            option("header", "anthropic-version: 2023-06-01");
        }
    }
    options.push_str(&format!("max-time = {TIMEOUT}\nsilent\nshow-error\n"));
    // Le corps par l'entrée aussi : une ligne de commande a une taille limitée.
    options.push_str(&format!("data-binary = \"{}\"\n", escape(&body.to_string())));

    let mut child = Command::new("curl")
        .args(["--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|why| format!("curl is needed to reach the model, and could not be run: {why}"))?;
    child.stdin.take().expect("l'entrée de curl").write_all(options.as_bytes()).map_err(|why| why.to_string())?;
    let done = child.wait_with_output().map_err(|why| why.to_string())?;
    let out = String::from_utf8_lossy(&done.stdout).to_string();
    if done.status.success() && !out.trim().is_empty() {
        return Ok(out);
    }
    let said = String::from_utf8_lossy(&done.stderr).trim().to_string();
    Err(match said.is_empty() {
        true => format!("{url} said nothing"),
        false => said,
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
    body
}

pub(super) fn openai_body(model: &Model, system: &str, turns: &[Turn], offers: &[Offer]) -> Value {
    let mut messages = vec![json!({ "role": "system", "content": system })];
    for turn in turns {
        messages.push(match turn {
            Turn::Ask(text) => json!({ "role": "user", "content": text }),
            Turn::Model { text, calls } => json!({
                "role": "assistant",
                "content": text,
                "tool_calls": calls.iter().map(|call| json!({
                    "id": call.id,
                    "type": "function",
                    "function": { "name": call.name, "arguments": call.args.to_string() },
                })).collect::<Vec<_>>(),
            }),
            Turn::Result { id, text } => json!({ "role": "tool", "tool_call_id": id, "content": text }),
        });
    }
    let tools: Vec<Value> = offers
        .iter()
        .map(|offer| json!({ "type": "function", "function": { "name": offer.name, "description": offer.about, "parameters": offer.params } }))
        .collect();
    with_options(json!({ "model": model.name, "messages": messages, "tools": tools, "tool_choice": "auto", "temperature": 0 }), model)
}

pub(super) fn openai_said(value: &Value) -> Option<Said> {
    let message = value.pointer("/choices/0/message")?;
    let text = message.get("content").and_then(Value::as_str).unwrap_or_default().to_string();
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
    Some(Said { text, calls })
}

pub(super) fn anthropic_body(model: &Model, system: &str, turns: &[Turn], offers: &[Offer]) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    for turn in turns {
        match turn {
            Turn::Ask(text) => messages.push(json!({ "role": "user", "content": [{ "type": "text", "text": text }] })),
            Turn::Model { text, calls } => {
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
    with_options(json!({ "model": model.name, "max_tokens": room, "system": system, "messages": messages, "tools": tools, "temperature": 0 }), model)
}

pub(super) fn anthropic_said(value: &Value) -> Option<Said> {
    let content = value.get("content")?.as_array()?;
    let mut said = Said::default();
    for part in content {
        match part.get("type").and_then(Value::as_str) {
            Some("text") => said.text.push_str(part.get("text").and_then(Value::as_str).unwrap_or_default()),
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
