//! Socle git de la suite : le dépôt, ses identifiants d'objet, et de quoi lancer
//! une commande. Chaque outil y ajoute les lectures qui lui sont propres.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

/// Identifiant d'objet git (SHA-1 sur 20 octets ou SHA-256 sur 32).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Oid {
    bytes: [u8; 32],
    len: u8,
}

impl Oid {
    /// Identifiant réservé à la ligne des modifications non commitées : tout à
    /// zéro, celui que git emploie pour « aucun objet ». Il prend la longueur
    /// de `like`, car le graphe range des identifiants de taille fixe.
    pub fn worktree(like: &Oid) -> Oid {
        Oid { bytes: [0; 32], len: like.len }
    }

    pub fn is_worktree(self) -> bool {
        self.bytes == [0; 32]
    }

    pub fn from_hex(hex: &str) -> Option<Oid> {
        let h = hex.as_bytes();
        if (h.len() != 40 && h.len() != 64) || !h.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        let val = |c: u8| (c as char).to_digit(16).unwrap() as u8;
        let mut bytes = [0u8; 32];
        for (i, pair) in h.chunks(2).enumerate() {
            bytes[i] = val(pair[0]) << 4 | val(pair[1]);
        }
        Some(Oid { bytes, len: (h.len() / 2) as u8 })
    }

    pub fn from_bytes(b: &[u8]) -> Oid {
        let mut bytes = [0u8; 32];
        bytes[..b.len()].copy_from_slice(b);
        Oid { bytes, len: b.len() as u8 }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }

    pub fn to_hex(self) -> String {
        self.as_bytes().iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn short(self) -> String {
        let mut s = self.to_hex();
        s.truncate(7);
        s
    }
}

pub fn git(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(root)
        .args(["--no-pager", "-c", "core.quotePath=false"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null());
    cmd
}

/// Lance une commande git courte et renvoie sa sortie standard.
pub fn output(root: &Path, args: &[&str]) -> Result<String> {
    let out = git(root)
        .args(args)
        .output()
        .context("cannot run git: is it installed and on the PATH?")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Head {
    Branch(String),
    Detached(Oid),
    Unborn,
}

#[derive(Clone, Debug)]
pub struct Repo {
    pub root: PathBuf,
    /// Nom du dossier racine.
    pub name: String,
    /// Nom du dépôt distant, tiré de l'URL de `origin`.
    pub remote_name: Option<String>,
    /// URL du remote `origin`.
    pub remote_url: Option<String>,
    pub head: Head,
}

/// Nom du dépôt dans une URL de remote : `https://hôte/qui/nom.git`, `git@hôte:qui/nom.git`.
fn repo_name(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches(['/', '\\']);
    let url = url.strip_suffix(".git").unwrap_or(url);
    let name = url.rsplit(['/', '\\', ':']).next()?;
    (!name.is_empty()).then(|| name.to_string())
}

/// Où en est HEAD : sur une branche, détaché, ou avant le premier commit.
pub fn head(root: &Path) -> Head {
    let oid = output(root, &["rev-parse", "--verify", "-q", "HEAD"]).ok().and_then(|hex| Oid::from_hex(hex.trim()));
    match (output(root, &["symbolic-ref", "-q", "--short", "HEAD"]), oid) {
        (_, None) => Head::Unborn,
        (Ok(branch), Some(_)) => Head::Branch(branch.trim().to_string()),
        (Err(_), Some(oid)) => Head::Detached(oid),
    }
}

impl Repo {
    pub fn open(dir: &Path) -> Result<Repo> {
        let root = match output(dir, &["rev-parse", "--show-toplevel"]) {
            Ok(top) => PathBuf::from(top.trim()),
            Err(err) => {
                // Dépôt nu : pas de dossier de travail, mais un dossier git valide.
                if output(dir, &["rev-parse", "--git-dir"]).is_err() {
                    bail!("{} is not inside a git repository ({err})", dir.display());
                }
                dir.to_path_buf()
            }
        };
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| root.display().to_string());
        let head = head(&root);
        let remote_url = output(&root, &["remote", "get-url", "origin"])
            .ok()
            .map(|url| url.trim().to_string())
            .filter(|url| !url.is_empty());
        let remote_name = remote_url.as_deref().and_then(repo_name);
        Ok(Repo { root, name, remote_name, remote_url, head })
    }
}

/// L'opération qui a laissé des conflits, et ce qu'elle apporte.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Incoming {
    /// `merge`, `rebase`, `cherry-pick`, `revert` ; vide quand rien ne le dit
    /// (un `stash pop`, par exemple).
    pub operation: &'static str,
    /// La branche qui arrive ; ou son commit en abrégé, suivi de la branche où
    /// il se tient quand il n'est la tête d'aucune : `d84e5f5 (feature)`.
    pub name: String,
    /// La référence que git tient sur ce qui arrive : `MERGE_HEAD` et ses
    /// pareilles. Vide quand il n'y en a pas.
    pub head: &'static str,
}

impl Incoming {
    /// Ce qui reste à faire une fois tous les conflits réglés.
    pub fn conclusion(&self) -> &'static str {
        match self.operation {
            "merge" => "git commit concludes the merge",
            "rebase" => "git rebase --continue goes on",
            "cherry-pick" => "git cherry-pick --continue concludes",
            "revert" => "git revert --continue concludes",
            _ => "nothing is left to settle",
        }
    }
}

pub fn incoming(root: &Path) -> Incoming {
    let heads = [("MERGE_HEAD", "merge"), ("REBASE_HEAD", "rebase"), ("CHERRY_PICK_HEAD", "cherry-pick"), ("REVERT_HEAD", "revert")];
    for (head, operation) in heads {
        let Ok(hex) = output(root, &["rev-parse", "-q", "--verify", head]) else { continue };
        let hex = hex.trim();
        // Un rebase rejoue une branche que git nomme lui-même ; ailleurs, c'est
        // aux branches de dire laquelle porte ce commit.
        let name = match rebase(root).filter(|_| operation == "rebase").and_then(|rebase| rebase.branch) {
            Some(branch) if tips(root, hex).contains(&branch) => branch,
            Some(branch) => within(hex, Some(branch)),
            None => {
                let said = merge_subject(root).filter(|_| operation == "merge").unwrap_or_default();
                match branch_of(root, hex, |tip| said.contains(&format!("'{tip}'"))) {
                    Some((branch, true)) => branch,
                    Some((branch, false)) => within(hex, Some(branch)),
                    None => within(hex, None),
                }
            }
        };
        return Incoming { operation, name, head };
    }
    Incoming { operation: "", name: "theirs".to_string(), head: "" }
}

/// Nom de notre côté : la branche courante. HEAD détaché, c'est son commit en
/// abrégé, suivi de la branche où il se tient — pendant un rebase, celle sur
/// laquelle on rejoue : `9b8619e (main)` tant que rien n'est rejoué, puis
/// `a1b2c3d (onto main)`, car les commits déjà rejoués ne sont à aucune branche.
pub fn ours(root: &Path, head: &Head) -> String {
    let hex = match head {
        Head::Branch(name) => return name.clone(),
        Head::Unborn => return "ours".to_string(),
        Head::Detached(oid) => oid.to_hex(),
    };
    let Some(onto) = rebase(root).and_then(|rebase| rebase.onto) else {
        return within(&hex, branch_of(root, &hex, |_| false).map(|(branch, _)| branch));
    };
    let target = rebase_target(root);
    match branch_of(root, &onto, |tip| Some(tip) == target.as_deref()) {
        Some((branch, _)) if onto != hex => format!("{} (onto {branch})", short(&hex)),
        branch => within(&hex, branch.map(|(branch, _)| branch)),
    }
}

fn short(hex: &str) -> String {
    Oid::from_hex(hex).map(Oid::short).unwrap_or_else(|| hex.to_string())
}

/// Un commit qui n'est la tête d'aucune branche : son identifiant abrégé et,
/// entre parenthèses, la branche où il se tient quand on la connaît.
fn within(hex: &str, branch: Option<String>) -> String {
    match branch {
        Some(branch) => format!("{} ({branch})", short(hex)),
        None => short(hex),
    }
}

/// Nom court d'une branche, locale ou distante. `origin/HEAD` n'en est pas
/// une : c'est un renvoi vers la branche par défaut du dépôt distant.
fn branch_name(refname: &str) -> Option<String> {
    let remote = || refname.strip_prefix("refs/remotes/").filter(|name| !name.ends_with("/HEAD"));
    refname.strip_prefix("refs/heads/").or_else(remote).map(str::to_string)
}

/// Les branches dont `rev` est le dernier commit, les locales d'abord.
fn tips(root: &Path, rev: &str) -> Vec<String> {
    let refs = output(root, &["for-each-ref", "--points-at", rev, "--format=%(refname)", "refs/heads", "refs/remotes"]).unwrap_or_default();
    refs.lines().filter_map(branch_name).collect()
}

/// La branche où se tient un commit, et s'il en est la tête. Quand plusieurs
/// s'arrêtent sur lui, celle que `said` reconnaît — le nom donné en lançant
/// l'opération — passe devant. Quand aucune ne s'y arrête, c'est la plus
/// proche de celles qui le contiennent.
fn branch_of(root: &Path, hex: &str, said: impl Fn(&str) -> bool) -> Option<(String, bool)> {
    let mut tips = tips(root, hex);
    let at = tips.iter().position(|tip| said(tip)).unwrap_or(0);
    match tips.is_empty() {
        false => Some((tips.swap_remove(at), true)),
        true => holder(root, hex).map(|branch| (branch, false)),
    }
}

/// La branche qui contient `rev` plus bas que sa tête : la branche courante si
/// elle l'a, sinon la plus proche, celle que `git name-rev` retient.
fn holder(root: &Path, rev: &str) -> Option<String> {
    let ours = git(root).args(["merge-base", "--is-ancestor", rev, "HEAD"]).output().is_ok_and(|out| out.status.success());
    if let Some(current) = output(root, &["symbolic-ref", "-q", "--short", "HEAD"]).ok().filter(|_| ours) {
        return Some(current.trim().to_string());
    }
    let refs = ["--refs=refs/heads/*", "--refs=refs/remotes/*", "--exclude=refs/remotes/*/HEAD"];
    let named = output(root, &[&["name-rev", "--name-only", "--no-undefined"], &refs[..], &[rev]].concat()).ok()?;
    // `feature~2`, `remotes/origin/feature~3^2` : le chemin depuis la tête ne se lit pas ici.
    let name = named.trim().split(['~', '^']).next()?;
    let name = name.strip_prefix("remotes/").unwrap_or(name);
    (!name.is_empty()).then(|| name.to_string())
}

/// Ce que git retient d'un rebase en cours : la branche qu'il rejoue, et le
/// commit sur lequel il la pose.
struct Rebase {
    /// Aucune quand le rebase est parti de HEAD détaché.
    branch: Option<String>,
    onto: Option<String>,
}

fn rebase(root: &Path) -> Option<Rebase> {
    let dirs = output(root, &["rev-parse", "--git-path", "rebase-merge", "--git-path", "rebase-apply"]).ok()?;
    let dir = dirs.lines().map(|dir| root.join(dir)).find(|dir| dir.join("onto").is_file())?;
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok().map(|text| text.trim().to_string());
    Some(Rebase {
        branch: read("head-name").and_then(|name| name.strip_prefix("refs/heads/").map(str::to_string)),
        onto: read("onto").filter(|onto| !onto.is_empty()),
    })
}

/// Le nom donné à `git rebase` pour sa cible, tel que le journal de HEAD l'a
/// noté au départ : `rebase (start): checkout main`. Il ne sert qu'à choisir
/// entre des branches arrêtées sur le même commit.
fn rebase_target(root: &Path) -> Option<String> {
    const START: &str = "(start): checkout ";
    let entry = output(root, &["log", "-g", "-n", "1", "-F", &format!("--grep-reflog={START}"), "--format=%gs", "HEAD"]).ok()?;
    let (_, target) = entry.trim().split_once(START)?;
    Some(target.to_string())
}

/// Première ligne du message que git prépare pour la fusion en cours : elle
/// nomme ce qu'on fusionne, `Merge branch 'feature'`.
fn merge_subject(root: &Path) -> Option<String> {
    let path = output(root, &["rev-parse", "--git-path", "MERGE_MSG"]).ok()?;
    let message = std::fs::read_to_string(root.join(path.trim())).ok()?;
    message.lines().next().map(str::to_string)
}

/// Un chemin qui reste sous la racine du dépôt : rien d'absolu, aucun `..`.
pub fn inside(path: &str) -> bool {
    let path = Path::new(path);
    !path.as_os_str().is_empty() && !path.is_absolute() && path.components().all(|part| matches!(part, std::path::Component::Normal(_)))
}

/// Vrai quand git garde `AUTO_MERGE` pour l'opération en cours : l'arbre de ce
/// qu'il a fusionné de lui-même, marques de conflit comprises. Ce qui en diffère
/// dans le dossier de travail, c'est ce qu'on a résolu soi-même. La stratégie
/// `ort` l'écrit, celle de git depuis la version 2.34 ; sans opération en
/// cours, une référence oubliée là ne compte pas.
pub fn auto_merge(root: &Path) -> bool {
    !incoming(root).head.is_empty() && output(root, &["rev-parse", "-q", "--verify", "AUTO_MERGE^{tree}"]).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_inside_the_repository() {
        assert!(inside("src/lib/sort.ts") && inside("a.txt"));
        assert!(!inside("../a.txt") && !inside("src/../../a.txt") && !inside("/etc/passwd") && !inside(""));
    }

    #[test]
    fn branch_names_leave_the_remote_head_out() {
        assert_eq!(branch_name("refs/heads/feature/login").as_deref(), Some("feature/login"));
        assert_eq!(branch_name("refs/remotes/origin/main").as_deref(), Some("origin/main"));
        assert_eq!(branch_name("refs/remotes/origin/HEAD"), None);
        assert_eq!(branch_name("refs/tags/v1"), None);
        assert_eq!(within("0154ca21f09a8ad2557f12945a5e772d7e3d028f", Some("feature".to_string())), "0154ca2 (feature)");
        assert_eq!(within("0154ca21f09a8ad2557f12945a5e772d7e3d028f", None), "0154ca2");
    }

    #[test]
    fn repo_name_from_remote_url() {
        assert_eq!(repo_name("https://example.com/alice/gitlog-tui.git\n").as_deref(), Some("gitlog-tui"));
        assert_eq!(repo_name("git@example.com:alice/gitlog-tui.git").as_deref(), Some("gitlog-tui"));
        assert_eq!(repo_name("ssh://example.com/alice/tools/").as_deref(), Some("tools"));
        assert_eq!(repo_name("C:\\repos\\bare.git").as_deref(), Some("bare"));
        assert_eq!(repo_name(""), None);
    }
}
