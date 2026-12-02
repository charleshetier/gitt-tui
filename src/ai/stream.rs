//! La réponse du modèle, lue au fil de l'eau. Un modèle qui réfléchit peut
//! mettre plusieurs minutes à répondre : attendre la fin pour montrer quoi que
//! ce soit, c'est travailler à l'aveugle. La réponse est donc demandée en flux,
//! et chaque morceau est rendu à mesure — ce qu'il se dit, ce qu'il écrit.
//!
//! Un serveur qui ignore le flux, ou à qui la configuration le refuse, répond
//! d'un bloc : la même lecture s'en accommode, il n'y a simplement rien à voir
//! avant la fin.

use serde_json::{Value, json};

use crate::ai::client::{Call, Said, Stop, Usage, Wire, anthropic_said, openai_said};

/// Un morceau de ce que le modèle produit, à mesure qu'il arrive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Piece<'a> {
    /// Ce qu'il se dit avant de répondre.
    Thinking(&'a str),
    /// Ce qu'il répond.
    Text(&'a str),
}

/// Un appel d'outil en cours d'écriture : ses arguments arrivent par bouts.
#[derive(Default)]
struct Tool {
    id: String,
    name: String,
    args: String,
}

/// Assemble une réponse à partir des lignes d'un flux, dans l'un ou l'autre
/// dialecte.
pub struct Reader {
    wire: Wire,
    said: Said,
    tools: Vec<Tool>,
    /// Chez Anthropic, les blocs sont numérotés tous genres confondus : à quel
    /// outil répond chaque numéro.
    slots: Vec<Option<usize>>,
    stop: Option<String>,
    /// Vrai dès qu'un morceau de flux a été lu.
    streamed: bool,
    /// Ce qui n'était pas du flux : une réponse d'un bloc, ou une erreur.
    whole: String,
}

impl Reader {
    pub fn new(wire: Wire) -> Reader {
        Reader { wire, said: Said::default(), tools: Vec::new(), slots: Vec::new(), stop: None, streamed: false, whole: String::new() }
    }

    /// Prend une ligne de la réponse. L'erreur est celle que le fournisseur
    /// signale en cours de route.
    pub fn line(&mut self, line: &str, hear: &mut dyn FnMut(Piece)) -> Result<(), String> {
        let line = line.trim_end_matches(['\r', '\n']);
        let Some(data) = line.strip_prefix("data:") else {
            // Les autres lignes d'un flux n'apportent rien ; hors flux, c'est
            // la réponse elle-même.
            if !line.starts_with("event:") && !line.starts_with(':') && !line.trim().is_empty() {
                self.whole.push_str(line);
                self.whole.push('\n');
            }
            return Ok(());
        };
        let data = data.trim();
        if data == "[DONE]" {
            return Ok(());
        }
        let Ok(chunk) = serde_json::from_str::<Value>(data) else { return Ok(()) };
        self.streamed = true;
        match self.wire {
            Wire::OpenAi => self.openai(&chunk, hear),
            Wire::Anthropic => self.anthropic(&chunk, hear),
        }
    }

    fn openai(&mut self, chunk: &Value, hear: &mut dyn FnMut(Piece)) -> Result<(), String> {
        if let Some(message) = chunk.pointer("/error/message").and_then(Value::as_str) {
            return Err(message.to_string());
        }
        if let Some(usage) = chunk.get("usage").filter(|usage| usage.is_object()) {
            self.said.usage = Usage::openai(usage);
        }
        let Some(choice) = chunk.pointer("/choices/0") else { return Ok(()) };
        if let Some(stop) = choice.get("finish_reason").and_then(Value::as_str) {
            self.stop = Some(stop.to_string());
        }
        let Some(delta) = choice.get("delta") else { return Ok(()) };
        // Le raisonnement n'a pas de nom arrêté : vLLM dit l'un, d'autres l'autre.
        let thinking = ["reasoning_content", "reasoning"].iter().find_map(|key| delta.get(key).and_then(Value::as_str));
        if let Some(thinking) = thinking.filter(|text| !text.is_empty()) {
            self.said.thinking.push_str(thinking);
            hear(Piece::Thinking(thinking));
        }
        if let Some(text) = delta.get("content").and_then(Value::as_str).filter(|text| !text.is_empty()) {
            self.said.text.push_str(text);
            hear(Piece::Text(text));
        }
        for (at, call) in delta.get("tool_calls").and_then(Value::as_array).into_iter().flatten().enumerate() {
            let slot = call.get("index").and_then(Value::as_u64).map_or(at, |index| index as usize);
            while self.tools.len() <= slot {
                self.tools.push(Tool::default());
            }
            let tool = &mut self.tools[slot];
            if let Some(id) = call.get("id").and_then(Value::as_str).filter(|id| !id.is_empty()) {
                tool.id = id.to_string();
            }
            // Le nom arrive une fois ; certains serveurs le répètent à chaque
            // morceau, d'où le soin de ne pas l'ajouter à lui-même.
            if let Some(name) = call.pointer("/function/name").and_then(Value::as_str).filter(|_| tool.name.is_empty()) {
                tool.name = name.to_string();
            }
            match call.pointer("/function/arguments") {
                Some(Value::String(part)) => tool.args.push_str(part),
                Some(whole @ Value::Object(_)) => tool.args = whole.to_string(),
                _ => {}
            }
        }
        Ok(())
    }

    fn anthropic(&mut self, chunk: &Value, hear: &mut dyn FnMut(Piece)) -> Result<(), String> {
        let slot = chunk.get("index").and_then(Value::as_u64).map(|index| index as usize);
        match chunk.get("type").and_then(Value::as_str) {
            Some("error") => {
                return Err(chunk.pointer("/error/message").and_then(Value::as_str).unwrap_or("the provider reported an error").to_string());
            }
            Some("message_start") => {
                self.said.usage.input = chunk.pointer("/message/usage/input_tokens").and_then(Value::as_u64).unwrap_or(0);
            }
            Some("content_block_start") => {
                let Some(slot) = slot else { return Ok(()) };
                while self.slots.len() <= slot {
                    self.slots.push(None);
                }
                if chunk.pointer("/content_block/type").and_then(Value::as_str) == Some("tool_use") {
                    let text = |key: &str| chunk.pointer(&format!("/content_block/{key}")).and_then(Value::as_str).unwrap_or_default().to_string();
                    self.slots[slot] = Some(self.tools.len());
                    self.tools.push(Tool { id: text("id"), name: text("name"), args: String::new() });
                }
            }
            Some("content_block_delta") => {
                let text = |key: &str| chunk.pointer(&format!("/delta/{key}")).and_then(Value::as_str).unwrap_or_default();
                match chunk.pointer("/delta/type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        self.said.text.push_str(text("text"));
                        hear(Piece::Text(text("text")));
                    }
                    Some("thinking_delta") => {
                        self.said.thinking.push_str(text("thinking"));
                        hear(Piece::Thinking(text("thinking")));
                    }
                    Some("input_json_delta") => {
                        let tool = slot.and_then(|slot| self.slots.get(slot).copied().flatten());
                        if let Some(tool) = tool.and_then(|tool| self.tools.get_mut(tool)) {
                            tool.args.push_str(text("partial_json"));
                        }
                    }
                    _ => {}
                }
            }
            Some("message_delta") => {
                if let Some(stop) = chunk.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    self.stop = Some(stop.to_string());
                }
                if let Some(output) = chunk.pointer("/usage/output_tokens").and_then(Value::as_u64) {
                    self.said.usage.output = output;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// La réponse entière. Une erreur vide veut dire que rien n'est arrivé du
    /// tout : à l'appelant de dire pourquoi.
    pub fn finish(self) -> Result<Said, String> {
        if !self.streamed {
            let whole = self.whole.trim();
            if whole.is_empty() {
                return Err(String::new());
            }
            let start: String = whole.chars().take(140).collect();
            let value: Value = serde_json::from_str(whole).map_err(|_| format!("the answer is not JSON: {start}"))?;
            // Une erreur du fournisseur arrive en JSON : on montre ce qu'il en dit.
            if let Some(message) = value.pointer("/error/message").and_then(Value::as_str) {
                return Err(message.to_string());
            }
            return match self.wire {
                Wire::OpenAi => openai_said(&value),
                Wire::Anthropic => anthropic_said(&value),
            }
            .ok_or_else(|| format!("the answer has no message: {start}"));
        }
        let mut said = self.said;
        said.stop = Stop::of(self.wire, self.stop.as_deref());
        for tool in self.tools.into_iter().filter(|tool| !tool.name.is_empty()) {
            // Des arguments coupés en route ne se lisent pas : l'appel est
            // perdu, et la raison de l'arrêt dira pourquoi.
            let args = match tool.args.trim() {
                "" => json!({}),
                text => match serde_json::from_str(text) {
                    Ok(args) => args,
                    Err(_) => continue,
                },
            };
            let id = if tool.id.is_empty() { tool.name.clone() } else { tool.id };
            said.calls.push(Call { id, name: tool.name, args });
        }
        Ok(said)
    }
}
