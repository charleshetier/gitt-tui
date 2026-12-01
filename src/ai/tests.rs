//! Tests de la demande au modèle : ce qu'on lui envoie, ce qu'on comprend de sa
//! réponse, et ce que ses outils rendent. Aucun appel réseau : les deux
//! dialectes sont vérifiés sur leurs corps et leurs réponses, telles que les
//! fournisseurs les écrivent.

use std::path::PathBuf;
use std::process::Command;

use serde_json::{Map, Value, json};

use super::*;
use crate::ai::brief::{Block, Conflict};
use crate::ai::client::{self, Model, Offer, Said, Turn, Wire};
use crate::kit::config::{Provider, Secret};

fn model(wire: Wire) -> Model {
    Model {
        provider: "lmstudio".to_string(),
        name: "petit-modele".to_string(),
        url: "http://127.0.0.1:1222/v1/chat/completions".to_string(),
        key: Secret::Text("sk-pour-le-test".to_string()),
        wire,
        options: Map::new(),
        headers: Vec::new(),
        output: None,
    }
}

fn offers() -> Vec<Offer> {
    vec![Offer { name: "grep", about: "cherche", params: json!({ "type": "object" }) }]
}

/// Un dépôt minuscule : deux commits, et un fichier déplacé.
fn repo(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gitt-ai-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let git = |args: &[&str]| {
        let done = Command::new("git")
            .current_dir(&dir)
            .args(["-c", "user.name=Alice", "-c", "user.email=alice@example.com", "-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .expect("git doit être dans le PATH");
        assert!(done.status.success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("un.txt"), "alpha\nbeta\ngamma\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "Premier"]);
    std::fs::write(dir.join("deux.txt"), "beta vit ici maintenant\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "beta change de fichier"]);
    dir
}

/// Le dialecte d'OpenAI : la consigne en tête, les appels d'outils rendus en
/// texte, et les résultats dans leur propre message.
#[test]
fn what_an_openai_provider_receives() {
    let turns = vec![
        Turn::Ask("le conflit".to_string()),
        Turn::Model {
            text: "je regarde".to_string(),
            calls: vec![Call { id: "c1".to_string(), name: "grep".to_string(), args: json!({ "pattern": "beta" }) }],
        },
        Turn::Result { id: "c1".to_string(), text: "deux.txt:1".to_string() },
    ];
    let body = client::openai_body(&model(Wire::OpenAi), "ta mission", &turns, &offers());
    assert_eq!(body["model"], "petit-modele");
    assert_eq!(body["messages"][0], json!({ "role": "system", "content": "ta mission" }));
    assert_eq!(body["messages"][1], json!({ "role": "user", "content": "le conflit" }));
    let call = &body["messages"][2]["tool_calls"][0];
    assert_eq!(call["function"]["name"], "grep");
    // Les arguments voyagent en texte : du JSON dans du JSON.
    assert_eq!(call["function"]["arguments"], "{\"pattern\":\"beta\"}");
    assert_eq!(body["messages"][3], json!({ "role": "tool", "tool_call_id": "c1", "content": "deux.txt:1" }));
    assert_eq!(body["tools"][0]["function"]["name"], "grep");
}

#[test]
fn what_an_openai_provider_answers() {
    let answer = json!({
        "choices": [{ "message": {
            "content": "je propose",
            "tool_calls": [{ "id": "c7", "type": "function", "function": { "name": "propose", "arguments": "{\"lines\":[\"a\"],\"why\":\"parce que\"}" } }],
        } }],
    });
    let said = client::openai_said(&answer).expect("une réponse");
    assert_eq!(said.text, "je propose");
    assert_eq!(said.calls.len(), 1);
    assert_eq!(said.calls[0].name, "propose");
    assert_eq!(said.calls[0].args["why"], "parce que");
    // Certains serveurs locaux ne mettent pas d'identifiant : le nom en tient lieu.
    let plain = json!({ "choices": [{ "message": { "content": null, "tool_calls": [{ "function": { "name": "grep", "arguments": "{}" } }] } }] });
    let said = client::openai_said(&plain).expect("une réponse");
    assert_eq!((said.text.as_str(), said.calls[0].id.as_str()), ("", "grep"));
}

/// Le dialecte d'Anthropic : la consigne à part, et les résultats d'outils
/// réunis dans un seul message.
#[test]
fn what_an_anthropic_provider_receives() {
    let calls = |id: &str, name: &str| Call { id: id.to_string(), name: name.to_string(), args: json!({}) };
    let turns = vec![
        Turn::Ask("le conflit".to_string()),
        Turn::Model { text: String::new(), calls: vec![calls("a", "grep"), calls("b", "git_log")] },
        Turn::Result { id: "a".to_string(), text: "rien".to_string() },
        Turn::Result { id: "b".to_string(), text: "un commit".to_string() },
    ];
    let body = client::anthropic_body(&model(Wire::Anthropic), "ta mission", &turns, &offers());
    assert_eq!(body["system"], "ta mission");
    assert_eq!(body["messages"][0]["content"][0]["text"], "le conflit");
    // Un message d'assistant sans texte ne porte que ses appels.
    assert_eq!(body["messages"][1]["content"].as_array().unwrap().len(), 2);
    assert_eq!(body["messages"][1]["content"][0]["type"], "tool_use");
    let results = body["messages"][2]["content"].as_array().unwrap();
    assert_eq!(results.len(), 2, "les deux résultats tiennent dans un seul message");
    assert_eq!(results[1]["tool_use_id"], "b");
    assert_eq!(body["tools"][0]["input_schema"], json!({ "type": "object" }));
}

#[test]
fn what_an_anthropic_provider_answers() {
    let answer = json!({ "content": [
        { "type": "text", "text": "voici " },
        { "type": "text", "text": "pourquoi" },
        { "type": "tool_use", "id": "t1", "name": "read_file", "input": { "path": "un.txt" } },
    ] });
    let said = client::anthropic_said(&answer).expect("une réponse");
    assert_eq!(said.text, "voici pourquoi");
    assert_eq!((said.calls[0].name.as_str(), said.calls[0].args["path"].as_str()), ("read_file", Some("un.txt")));
}

/// Les options de `curl` tiennent sur des lignes entre guillemets : le corps y
/// passe entier, et la clé n'est jamais dans la ligne de commande.
#[test]
fn the_body_survives_the_options_of_curl() {
    assert_eq!(client::escape("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
}

/// L'adresse et le dialecte viennent du fournisseur ; les deux qu'on connaît
/// n'ont rien à déclarer.
#[test]
fn where_each_provider_is_reached() {
    let anthropic = Model::of(&Provider::named("anthropic"), "claude").expect("un modèle");
    assert_eq!((anthropic.wire, anthropic.url.as_str()), (Wire::Anthropic, "https://api.anthropic.com/v1/messages"));
    assert_eq!(anthropic.key, Secret::Env("ANTHROPIC_API_KEY".to_string()));
    let openai = Model::of(&Provider::named("openai"), "gpt").expect("un modèle");
    assert_eq!((openai.wire, openai.url.as_str()), (Wire::OpenAi, "https://api.openai.com/v1/chat/completions"));
    // Un fournisseur local parle le dialecte d'OpenAI, et dit où il écoute.
    let mut local = Provider::named("lmstudio");
    local.base_url = Some("http://127.0.0.1:1222/v1/".to_string());
    let local = Model::of(&local, "petit").expect("un modèle");
    assert_eq!((local.wire, local.url.as_str()), (Wire::OpenAi, "http://127.0.0.1:1222/v1/chat/completions"));
    assert_eq!(local.label(), "lmstudio/petit");
    // Un fournisseur inconnu sans adresse : on dit ce qui manque.
    let orphan = Model::of(&Provider::named("maison"), "petit");
    assert_eq!(orphan, Err("provider.maison has no options.baseURL in providers.json".to_string()));
    // Sans configuration, rien n'est lancé pour rien.
    assert!(Model::from_config().is_err());
}

/// Ce que le modèle rend s'écrit de plusieurs façons : un tableau de lignes, un
/// seul texte, et parfois des marqueurs de conflit qui n'ont rien à faire là.
#[test]
fn the_lines_of_a_proposal() {
    let call = |args: Value| Call { id: "p".to_string(), name: tools::PROPOSE.to_string(), args };
    let made = proposal(
        &call(json!({
            "lines": ["un", "deux\ntrois"],
            "why": "  parce que  ",
            "confidence": "high",
            "notes": ["beta vit dans deux.txt:1"],
            "alternatives": [{ "label": "garder le nôtre", "lines": ["un"], "why": "si leur refonte est abandonnée" }],
        })),
        &model(Wire::OpenAi),
        vec!["grep beta".to_string()],
    )
    .expect("une proposition");
    assert_eq!(made.lines, ["un", "deux", "trois"]);
    assert_eq!((made.why.as_str(), made.confidence.as_str()), ("parce que", "high"));
    assert_eq!(made.notes, ["beta vit dans deux.txt:1"]);
    assert_eq!(made.ideas[0].label, "garder le nôtre");
    assert_eq!(made.looked, ["grep beta"]);
    // L'idée retenue donne ses lignes et sa raison ; sinon, celles de tête.
    assert_eq!(made.lines(Some(0)), ["un"]);
    assert_eq!(made.why(Some(0)), "si leur refonte est abandonnée");
    assert_eq!(made.why(None), "parce que");
    assert_eq!(made.lines(Some(9)), ["un", "deux", "trois"], "une idée qui n'existe pas ne change rien");

    // Un seul texte, et des marqueurs : on redécoupe, on jette les marqueurs.
    let made = proposal(&call(json!({ "lines": "<<<<<<< HEAD\nun\n=======\ndeux\n>>>>>>> leur", "why": "" })), &model(Wire::OpenAi), vec![])
        .expect("une proposition");
    assert_eq!(made.lines, ["un", "deux"]);
    // Un bloc vide est une réponse : le passage disparaît.
    let made = proposal(&call(json!({ "lines": [], "why": "ce code est mort" })), &model(Wire::OpenAi), vec![]).expect("une proposition");
    assert!(made.lines.is_empty());
    // Sans lignes, il n'y a rien à examiner.
    assert!(proposal(&call(json!({ "why": "j'ai oublié" })), &model(Wire::OpenAi), vec![]).is_err());
}

/// Les outils : de quoi suivre du code qui a changé de fichier, et rien d'autre
/// que de la lecture.
#[test]
fn the_tools_read_the_repository() {
    let dir = repo("tools");
    let run = |name: &str, args: Value| tools::run(&dir, name, &args);

    let log = run("git_log", json!({ "limit": 5 }));
    assert!(log.contains("beta change de fichier") && log.contains("Premier"), "{log}");
    assert!(run("git_log", json!({ "path": "deux.txt" })).lines().count() == 1);

    let grep = run("grep", json!({ "pattern": "beta" }));
    assert!(grep.contains("un.txt:2:beta") && grep.contains("deux.txt:1:beta vit ici"), "{grep}");

    assert_eq!(run("read_file", json!({ "path": "un.txt", "from": 2, "to": 2 })), "2\tbeta");
    assert!(run("read_file", json!({ "path": "un.txt", "from": 9 })).contains("no line in that range"));
    // Rien ne sort du dépôt, et ce qui manque se dit sans faire échouer le tour.
    assert!(run("read_file", json!({ "path": "../ailleurs" })).contains("must stay inside"));
    assert!(run("read_file", json!({ "path": "/etc/hostname" })).contains("must stay inside"));
    assert!(run("read_file", json!({ "path": "nulle-part.txt" })).contains("cannot be read"));

    assert!(run("git_show", json!({ "rev": "HEAD", "path": "un.txt" })).contains("gamma"));
    assert!(run("git_show", json!({ "rev": "HEAD" })).contains("beta change de fichier"));
    assert!(run("git_diff", json!({ "from": "HEAD~1", "to": "HEAD" })).contains("deux.txt"));
    assert!(run("git_diff", json!({ "from": "HEAD" })).contains("from and to are needed"));
    assert!(run("fais_le_cafe", json!({})).contains("no tool called"));
    // L'outil de la réponse est bien offert, et c'est le dernier mot.
    assert!(tools::offers().iter().any(|offer| offer.name == tools::PROPOSE));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Une réponse trop longue est coupée, et le modèle sait qu'il peut en demander
/// moins à la fois.
#[test]
fn long_answers_are_cut() {
    let dir = repo("long");
    let many: String = (1..400).map(|number| format!("ligne {number}\n")).collect();
    std::fs::write(dir.join("gros.txt"), &many).unwrap();
    let read = tools::run(&dir, "read_file", &json!({ "path": "gros.txt" }));
    assert!(read.ends_with("ask for a narrower range to see the rest"));
    assert!(read.lines().count() <= 202, "{}", read.lines().count());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Le dossier donné au modèle : les trois versions du bloc, son contexte, et les
/// commits de chaque côté.
#[test]
fn the_brief_shows_both_sides() {
    let dir = repo("brief");
    let lines = |text: &str| text.lines().map(str::to_string).collect::<Vec<_>>();
    let conflict = Conflict {
        root: dir.clone(),
        repo: "gitt-tui".to_string(),
        path: "src/un.rs".to_string(),
        operation: "rebase".to_string(),
        ours: "main".to_string(),
        theirs: "feature/sort".to_string(),
        blocks: vec![Block {
            line: 12,
            base: lines("let a = 1;"),
            ours: lines("let a = 2;"),
            theirs: lines("let a = 3;"),
            before: lines("fn main() {"),
            after: lines("}"),
        }],
    };
    let brief = conflict.brief();
    assert!(brief.contains("rebase of feature/sort into main"), "{brief}");
    assert!(brief.contains("src/un.rs, block at line 12"));
    assert!(brief.contains("--- BASE (1 lines)\nlet a = 1;"));
    assert!(brief.contains("--- OURS (1 lines)\nlet a = 2;"));
    assert!(brief.contains("--- THEIRS (1 lines)\nlet a = 3;"));
    assert!(brief.contains("the lines just above the block\nfn main() {"));
    assert!(brief.contains("git_show :1:src/un.rs"), "les trois versions entières restent lisibles");
    // La mission ne dépend pas du conflit : elle peut être mise en cache.
    let system = brief::system();
    assert!(system.contains("propose") && system.contains("BASE"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Un conflit sans opération en cours (un `stash pop`) se dit quand même.
#[test]
fn a_conflict_without_an_operation() {
    let conflict = Conflict {
        root: PathBuf::from("/nulle/part"),
        repo: "x".to_string(),
        path: "a.txt".to_string(),
        operation: String::new(),
        ours: "main".to_string(),
        theirs: "theirs".to_string(),
        blocks: vec![Block { line: 1, ours: vec!["a".to_string()], ..Block::default() }],
    };
    let brief = conflict.brief();
    assert!(brief.contains("Conflicts on main, with no operation in progress."), "{brief}");
    assert!(brief.contains("--- BASE (nothing)"));
}

/// Ce qui s'affiche pendant l'attente : l'outil en cours, dit en quelques mots.
#[test]
fn what_the_model_is_doing() {
    let call = |name: &str, args: Value| Call { id: "x".to_string(), name: name.to_string(), args };
    assert_eq!(doing(&call("grep", json!({ "pattern": "beta" }))), "grep beta");
    assert_eq!(doing(&call("git_log", json!({ "range": "a..b", "path": "un.txt" }))), "git_log a..b");
    assert_eq!(doing(&call("read_file", json!({ "path": "un.txt" }))), "read_file un.txt");
    assert_eq!(doing(&call(tools::PROPOSE, json!({}))), tools::PROPOSE);
}

/// Un `Said` sans appel d'outil ne clôt rien : c'est le tour de boucle qui le
/// relance, et la conversation reste lisible dans les deux dialectes.
#[test]
fn a_said_without_a_call() {
    let said = Said::default();
    assert!(said.calls.is_empty() && said.text.is_empty());
    let turns = vec![Turn::Model { text: "je ne sais pas".to_string(), calls: Vec::new() }];
    let body = client::openai_body(&model(Wire::OpenAi), "m", &turns, &[]);
    assert_eq!(body["messages"][1]["tool_calls"].as_array().unwrap().len(), 0);
    let body = client::anthropic_body(&model(Wire::Anthropic), "m", &turns, &[]);
    assert_eq!(body["messages"][0]["content"][0]["text"], "je ne sais pas");
}

/// Le chemin d'un fichier d'instructions reste sous le dossier de configuration ;
/// ce qu'on ne peut pas lire se dit dans la consigne, sans tout arrêter.
#[test]
fn instructions_that_cannot_be_read() {
    assert!(!brief::system().contains("could not be read"), "sans configuration, rien n'est ajouté");
}

/// Ce que la configuration déclare pour un modèle part dans la requête, et a le
/// dernier mot sur nos valeurs par défaut — sans jamais toucher à ce qui porte
/// la conversation.
#[test]
fn the_options_of_a_model_reach_the_request() {
    let mut model = model(Wire::OpenAi);
    model.options = json!({
        "temperature": 0.6,
        "top_p": 0.95,
        "top_k": 20,
        "chat_template_kwargs": { "enable_thinking": true },
        "messages": "on n'y touche pas",
    })
    .as_object()
    .unwrap()
    .clone();
    let body = client::openai_body(&model, "mission", &[Turn::Ask("le conflit".to_string())], &offers());
    assert_eq!(body["temperature"], 0.6, "la configuration passe devant notre défaut");
    assert_eq!(body["top_k"], 20);
    assert_eq!(body["chat_template_kwargs"]["enable_thinking"], true, "un vLLM qui ne réfléchit pas par défaut");
    assert_eq!(body["messages"][1]["content"], "le conflit", "la conversation reste la nôtre");
    assert_eq!(body["tool_choice"], "auto");
    // Chez Anthropic, la limite de sortie devient max_tokens.
    model.wire = Wire::Anthropic;
    model.output = Some(32768);
    let body = client::anthropic_body(&model, "mission", &[], &[]);
    assert_eq!(body["max_tokens"], 32768);
    assert_eq!(body["system"], "mission");
}

/// Un fournisseur d'entreprise peut exiger des en-têtes en plus de la clé ; ils
/// se lisent comme le reste, `{env:…}` compris.
#[test]
fn the_headers_of_a_provider() {
    let config = crate::kit::config::Config::of(&[(
        "providers.json",
        r#"{ "provider": { "portail": { "options": {
            "baseURL": "https://portail.example/v1",
            "apiKey": "{env:PATH}",
            "headers": { "x-tenant": "geneve", "x-key": "{env:GITT_PAS_DE_VARIABLE}" }
        } } } }"#,
    )]);
    let portail = config.providers.get("portail").expect("le fournisseur");
    assert_eq!(portail.headers, [("x-tenant".to_string(), "geneve".to_string())]);
    assert_eq!(config.notes, ["providers.json: provider.portail.options.headers.x-key: $GITT_PAS_DE_VARIABLE is not set"]);
    let model = Model::of(portail, "inconnu").expect("un modèle");
    assert_eq!(model.headers, portail.headers);
    assert!(model.options.is_empty(), "un modèle que la configuration ne décrit pas n'ajoute rien");
}

/// La configuration d'opencode telle qu'on l'écrit vraiment : des commentaires,
/// des virgules de fin, et des champs que gitt n'utilise pas.
#[test]
fn a_real_opencode_configuration() {
    let config = crate::kit::config::Config::of(&[(
        "providers.json",
        r##"{
          "provider": {
            "ocsinQwen3.6Dev": {
              "npm": "@ai-sdk/openai-compatible",
              "name": "OCSIN (dev)",
              "options": {
                "baseURL": "https://qwen.example.ch/v1",
                "apiKey": "{env:OCSIN_LLM_API_KEY}",
              },
              "models": {
                "qwen36-35b-a3b-fp8": {
                  "id": "qwen36-35b-a3b-fp8",
                  "name": "Qwen3.6-35b-a3b-fp8",
                  "reasoning": true,
                  "tool_call": true,
                  "interleaved": { "field": "reasoning" }, // lu depuis `reasoning` seulement
                  "options": {
                    "temperature": 0.6,
                    "chat_template_kwargs": { "enable_thinking": true, "preserve_thinking": true },
                  },
                  "variants": { "fast": { "temperature": 0.7 } },
                  "limit": { "context": 130000, "output": 32768 },
                },
              },
            },
          },
          "model": "ocsinQwen3.6Dev/qwen36-35b-a3b-fp8",
        }"##,
    )]);
    assert_eq!(config.notes, [] as [String; 0], "rien à signaler : le fichier se lit tel quel");
    let (id, name) = config.providers.default.clone().expect("un modèle par défaut");
    assert_eq!((id.as_str(), name.as_str()), ("ocsinQwen3.6Dev", "qwen36-35b-a3b-fp8"));
    let provider = config.providers.get(&id).expect("le fournisseur");
    assert_eq!(provider.api_key, Some(Secret::Env("OCSIN_LLM_API_KEY".to_string())));
    let model = Model::of(provider, &name).expect("un modèle");
    // Un `npm` compatible OpenAI : le dialecte et l'adresse en découlent.
    assert_eq!((model.wire, model.url.as_str()), (Wire::OpenAi, "https://qwen.example.ch/v1/chat/completions"));
    assert_eq!(model.label(), "ocsinQwen3.6Dev/qwen36-35b-a3b-fp8");
    assert_eq!(model.output, Some(32768));
    // Le mode de réflexion de ce serveur ne s'obtient que par les options.
    let body = client::openai_body(&model, "mission", &[], &offers());
    assert_eq!(body["chat_template_kwargs"]["enable_thinking"], true);
    assert_eq!(body["chat_template_kwargs"]["preserve_thinking"], true);
    assert_eq!(body["temperature"], 0.6);
    assert_eq!(body["model"], "qwen36-35b-a3b-fp8");
}

/// Deux blocs d'un même fichier partent dans un seul dossier, numérotés ; un
/// seul se dit sans numéro, comme avant.
#[test]
fn several_blocks_in_one_brief() {
    let block = |line: usize, text: &str| Block { line, base: vec![text.to_string()], ours: vec![format!("{text} ours")], ..Block::default() };
    let mut conflict = Conflict {
        root: PathBuf::from("/nulle/part"),
        repo: "x".to_string(),
        path: "a.rs".to_string(),
        operation: "merge".to_string(),
        ours: "main".to_string(),
        theirs: "feature".to_string(),
        blocks: vec![block(3, "un"), block(40, "deux")],
    };
    let brief = conflict.brief();
    assert!(brief.contains("File: a.rs, 2 blocks to resolve. Call propose once for each, with its number."), "{brief}");
    assert!(brief.contains("=== Block 1, at line 3\n\n--- BASE (1 lines)\nun\n"), "{brief}");
    assert!(brief.contains("=== Block 2, at line 40\n\n--- BASE (1 lines)\ndeux\n"), "{brief}");
    conflict.blocks.truncate(1);
    let brief = conflict.brief();
    assert!(brief.contains("File: a.rs, block at line 3.") && !brief.contains("=== Block"), "{brief}");
    // La consigne dit comment répondre à plusieurs, et l'outil porte le numéro.
    assert!(brief::system().contains("call propose once per block"));
    let propose = tools::offers().into_iter().find(|offer| offer.name == tools::PROPOSE).expect("propose");
    assert!(propose.params["properties"]["block"].is_object());
}

/// L'échange à plusieurs blocs, sans réseau : le modèle fouille une fois, puis
/// propose bloc par bloc ; on lui dit ce qu'il reste, et tout s'arrête quand
/// chaque bloc a la sienne.
#[test]
fn a_talk_about_several_blocks() {
    let dir = repo("talk");
    let block = |line: usize| Block { line, ours: vec!["a".to_string()], theirs: vec!["b".to_string()], ..Block::default() };
    let conflict = Conflict {
        root: dir.clone(),
        repo: "x".to_string(),
        path: "un.txt".to_string(),
        operation: "merge".to_string(),
        ours: "main".to_string(),
        theirs: "feature".to_string(),
        blocks: vec![block(1), block(9), block(20)],
    };
    let model = model(Wire::OpenAi);
    let (say, heard) = std::sync::mpsc::channel();
    let call = |id: &str, name: &str, args: Value| Call { id: id.to_string(), name: name.to_string(), args };
    let said = |calls: Vec<Call>| Said { text: String::new(), calls };
    let last = |talk: &Talk| match talk.turns.last() {
        Some(Turn::Result { text, .. }) | Some(Turn::Ask(text)) => text.clone(),
        other => panic!("un résultat était attendu, pas {other:?}"),
    };
    let mut talk = Talk::new(&conflict, &model, Some("  garde leur refonte "));
    assert!(matches!(&talk.turns[0], Turn::Ask(brief) if brief.ends_with("The reader adds: garde leur refonte\n")));

    // Il regarde d'abord : l'outil tourne, et l'écran sait ce qu'il fait.
    assert_eq!(talk.hear(said(vec![call("c1", "grep", json!({ "pattern": "beta" }))]), &say), Ok(false));
    assert!(last(&talk).contains("deux.txt:1:beta"));
    assert!(matches!(heard.try_recv(), Ok(Step::Doing(what)) if what == "grep beta"));

    // Deux propositions d'un coup, dans le désordre : chacune va à son bloc.
    let two = said(vec![
        call("p3", tools::PROPOSE, json!({ "block": 3, "lines": ["trois"], "why": "w3" })),
        call("p1", tools::PROPOSE, json!({ "block": 1, "lines": ["un"], "why": "w1" })),
    ]);
    assert_eq!(talk.hear(two, &say), Ok(false));
    assert_eq!(last(&talk), "Noted. Still to resolve: block 2.");

    // Un numéro qui n'existe pas, puis une proposition sans lignes : il se reprend.
    assert_eq!(talk.hear(said(vec![call("p9", tools::PROPOSE, json!({ "block": 9, "lines": [] }))]), &say), Ok(false));
    assert_eq!(last(&talk), "there is no block 9: the blocks are numbered 1 to 3");
    assert_eq!(talk.hear(said(vec![call("p0", tools::PROPOSE, json!({ "block": 2 }))]), &say), Ok(false));
    assert!(last(&talk).starts_with("propose was called without lines"));

    // S'il s'arrête de parler, on lui rappelle ce qui manque — une fois.
    assert_eq!(talk.hear(Said { text: "voilà".to_string(), calls: Vec::new() }, &say), Ok(false));
    assert_eq!(last(&talk), "Call propose for each block still to resolve: block 2.");

    // Sans numéro, la proposition va au premier bloc qui attend : le dernier ici.
    assert_eq!(talk.hear(said(vec![call("p2", tools::PROPOSE, json!({ "lines": ["deux"], "why": "w2" }))]), &say), Ok(true));
    assert_eq!(last(&talk), "Noted. Every block has its proposal.");
    let made = talk.proposals();
    assert_eq!(made.iter().map(|proposal| (proposal.block, proposal.lines[0].as_str())).collect::<Vec<_>>(), [(0, "un"), (1, "deux"), (2, "trois")]);
    // Chacune sait ce que le modèle avait regardé avant de la faire.
    assert!(made.iter().all(|proposal| proposal.looked == ["grep beta"]));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Le modèle qui s'arrête en route laisse ce qu'il a fait : mieux vaut deux
/// propositions sur trois que rien. Sans aucune, c'est une erreur.
#[test]
fn a_talk_that_stops_halfway() {
    let conflict = Conflict {
        root: PathBuf::from("/nulle/part"),
        repo: "x".to_string(),
        path: "a.rs".to_string(),
        operation: "merge".to_string(),
        ours: "main".to_string(),
        theirs: "feature".to_string(),
        blocks: vec![Block::default(), Block::default()],
    };
    let model = model(Wire::OpenAi);
    let (say, _heard) = std::sync::mpsc::channel();
    let silent = || Said { text: "je ne sais pas".to_string(), calls: Vec::new() };

    let mut talk = Talk::new(&conflict, &model, None);
    assert_eq!(talk.hear(silent(), &say), Ok(false));
    assert_eq!(talk.hear(silent(), &say), Err("je ne sais pas".to_string()));

    let mut talk = Talk::new(&conflict, &model, None);
    let one = Call { id: "p".to_string(), name: tools::PROPOSE.to_string(), args: json!({ "block": 2, "lines": ["x"], "why": "" }) };
    assert_eq!(talk.hear(Said { text: String::new(), calls: vec![one] }, &say), Ok(false));
    assert_eq!(talk.hear(silent(), &say), Ok(false));
    assert_eq!(talk.hear(silent(), &say), Ok(true), "ce qui est fait reste bon à prendre");
    assert_eq!(talk.proposals().len(), 1);
}
