//! User-authored skills: a prompt plus the tools and command patterns it may use.
//!
//! A skill lives in `<root>/.harnais/skills/<slug>/SKILL.md`. The file starts
//! with a small front-matter block (no YAML dependency) followed by the prompt:
//!
//! ```text
//! ---
//! name: review-rust
//! description: Review a Rust diff for correctness bugs.
//! tools: [bash, read_file]
//! allow: ["git diff*", "cargo *"]
//! permissions: excluded
//! ---
//! You are a strict Rust reviewer...
//! ```
//!
//! Roots are searched from least to most specific (`~/.harnais/skills`, next to
//! the executable, then the project), so a project skill overrides a user one
//! with the same slug, like `config.json`. `description` is shown by `/skills`;
//! `tools` filters the schemas offered to the model and `allow` narrows the
//! commands the skill may run on top of the active global permission mode.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};

use crate::{
    atomic,
    sessions::home_dir,
    tools::{approved, PermissionMode},
};

pub const VERSION: u64 = 1;
pub const MAX_IMPORT_BYTES: u64 = 1024 * 1024;
const SKILL_FILE: &str = "SKILL.md";
const MAX_PROMPT_BYTES: usize = 200 * 1024;

/// One loaded skill.
#[derive(Clone, Debug, PartialEq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    /// `None` means every built-in tool is offered.
    pub tools: Option<Vec<String>>,
    /// Command patterns (`*` and `?`) that must also match.
    pub allow: Vec<String>,
    /// An extra permission mode the skill can require, never loosen.
    pub permissions: Option<PermissionMode>,
    pub prompt: String,
    pub path: PathBuf,
}

impl Skill {
    pub fn permits_command(&self, command: &str) -> bool {
        if !self.allow.is_empty()
            && !self
                .allow
                .iter()
                .any(|pattern| wildcard_match(pattern, command))
        {
            return false;
        }
        self.permissions.is_none_or(|mode| approved(mode, command))
    }

    pub fn allows_tool(&self, name: &str) -> bool {
        self.tools
            .as_ref()
            .is_none_or(|tools| tools.iter().any(|tool| tool == name))
    }

    /// Human label for the tool list, shared by both front ends.
    pub fn tools_label(&self) -> String {
        self.tools
            .as_ref()
            .map_or("all".to_owned(), |tools| tools.join(", "))
    }

    /// Human label for the command patterns the skill allows.
    pub fn allow_label(&self) -> String {
        if self.allow.is_empty() {
            "all commands".to_owned()
        } else {
            self.allow.join(", ")
        }
    }
}

/// All skills visible in the current context, keyed by slug.
#[derive(Clone, Debug, Default)]
pub struct SkillStore {
    skills: BTreeMap<String, Skill>,
}

/// Project-local skills root, created on first import.
pub fn project_root(directory: &Path) -> PathBuf {
    directory.join(".harnais").join("skills")
}

impl SkillStore {
    /// Loads user, executable-relative and project skills in that order.
    pub fn discover(directory: &Path) -> Self {
        let mut roots = Vec::new();
        if let Some(home) = home_dir() {
            roots.push(home.join(".harnais").join("skills"));
        }
        if let Some(exe_dir) = env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf))
        {
            roots.push(exe_dir.join(".harnais").join("skills"));
        }
        roots.push(directory.join(".harnais").join("skills"));
        Self::from_roots(&roots)
    }

    fn from_roots(roots: &[PathBuf]) -> Self {
        let mut skills = BTreeMap::new();
        for root in roots {
            for skill in load_root(root) {
                skills.insert(skill.name.clone(), skill);
            }
        }
        Self { skills }
    }

    pub fn list(&self) -> Vec<&Skill> {
        self.skills.values().collect()
    }

    pub fn names(&self) -> Vec<String> {
        self.skills.keys().cloned().collect()
    }

    pub fn get(&self, name: &str) -> Option<&Skill> {
        self.skills.get(&normalize_name(name))
    }

    /// Removes a skill directory from disk and from this store.
    pub fn remove(&mut self, name: &str) -> Result<PathBuf> {
        let name = normalize_name(name);
        let Some(skill) = self.skills.get(&name) else {
            bail!("no skill named '{name}'");
        };
        let dir = skill
            .path
            .parent()
            .context("skill path has no directory")?
            .to_path_buf();
        check_skill_dir(&dir)?;
        fs::remove_dir_all(&dir).with_context(|| format!("cannot remove {}", dir.display()))?;
        self.skills.remove(&name);
        Ok(dir)
    }
}

fn check_skill_dir(dir: &Path) -> Result<()> {
    let file = dir.join(SKILL_FILE);
    if !file.is_file() {
        bail!("{} is not a skill directory", dir.display());
    }
    Ok(())
}

fn load_root(root: &Path) -> Vec<Skill> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut skills = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path().join(SKILL_FILE);
        if !path.is_file() {
            continue;
        }
        if let Ok(skill) = load_skill(&path) {
            skills.push(skill);
        }
    }
    skills
}

fn load_skill(path: &Path) -> Result<Skill> {
    let text =
        fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    if text.len() > MAX_PROMPT_BYTES {
        bail!("{} is too large to be a skill", path.display());
    }
    parse_skill(&text, path)
}

/// Parses the front matter and prompt body.
pub fn parse_skill(text: &str, path: &Path) -> Result<Skill> {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        bail!("{} has no '---' front matter", path.display());
    }
    let mut fields: BTreeMap<&str, &str> = BTreeMap::new();
    let mut closed = false;
    for line in lines.by_ref() {
        let trimmed = line.trim();
        if trimmed == "---" {
            closed = true;
            break;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            bail!("{} front matter line is not 'key: value'", path.display());
        };
        fields.insert(key.trim(), value.trim());
    }
    if !closed {
        bail!("{} has an unterminated front matter block", path.display());
    }
    let body: Vec<&str> = lines.collect();
    let prompt = body.join("\n").trim().to_owned();
    if prompt.is_empty() {
        bail!("{} has no prompt body", path.display());
    }
    let fallback = path
        .parent()
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = match fields.get("name") {
        Some(value) => {
            let raw = unquote(value);
            let name = normalize_name(&raw);
            if name.is_empty() || name != raw {
                bail!("{}: skill name must be a lowercase slug", path.display());
            }
            name
        }
        None => normalize_name(&fallback),
    };
    if name.is_empty() {
        bail!("{} has no usable skill name", path.display());
    }
    let description = fields
        .get("description")
        .map(|value| unquote(value))
        .unwrap_or_default();
    let tools = fields
        .get("tools")
        .map(|value| parse_list(value))
        .filter(|tools| !tools.is_empty());
    let allow = fields
        .get("allow")
        .map(|value| parse_list(value))
        .unwrap_or_default();
    let permissions = match fields.get("permissions").map(|value| unquote(value)) {
        None => None,
        Some(mode) if mode.is_empty() => None,
        Some(mode) => Some(
            PermissionMode::parse(&mode)
                .with_context(|| format!("unknown permission mode '{mode}'"))?,
        ),
    };
    Ok(Skill {
        name,
        description,
        tools,
        allow,
        permissions,
        prompt,
        path: path.to_path_buf(),
    })
}

/// Trims a quoted scalar.
fn unquote(value: &str) -> String {
    value.trim().trim_matches('"').trim_matches('\'').to_owned()
}

/// Accepts `[a, b]` and `a, b`.
fn parse_list(value: &str) -> Vec<String> {
    value
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(unquote)
        .filter(|item| !item.is_empty())
        .collect()
}

/// Lowercases and reduces a name to path-safe characters.
pub fn normalize_name(name: &str) -> String {
    let mut slug = String::new();
    for character in name.trim().to_ascii_lowercase().chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
            slug.push(character);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.trim_matches('-').to_owned()
}

/// Shell-style `*`/`?` matching, enough for command prefixes.
pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut retry) = (None, 0);
    while ti < text.len() {
        if pi < pattern.len() && (pattern[pi] == '?' || pattern[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pattern.len() && pattern[pi] == '*' {
            star = Some(pi);
            retry = ti;
            pi += 1;
        } else if let Some(star) = star {
            pi = star + 1;
            retry += 1;
            ti = retry;
        } else {
            return false;
        }
    }
    while pi < pattern.len() && pattern[pi] == '*' {
        pi += 1;
    }
    pi == pattern.len()
}

#[derive(Serialize, Deserialize)]
struct SkillFile {
    version: u64,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    tools: Option<Vec<String>>,
    #[serde(default)]
    allow: Vec<String>,
    #[serde(default)]
    permissions: Option<String>,
    prompt: String,
}

/// Writes a versioned JSON export.
pub fn export(skill: &Skill, path: &Path) -> Result<()> {
    let payload = SkillFile {
        version: VERSION,
        name: skill.name.clone(),
        description: skill.description.clone(),
        tools: skill.tools.clone(),
        allow: skill.allow.clone(),
        permissions: skill.permissions.map(|mode| mode.as_str().to_owned()),
        prompt: skill.prompt.clone(),
    };
    let mut bytes = serde_json::to_vec_pretty(&payload).context("could not encode skill")?;
    bytes.push(b'\n');
    atomic::write_atomic(path, &bytes).with_context(|| format!("cannot write {}", path.display()))
}

/// Reads and validates an imported skill file without writing anything.
pub fn read_import(path: &Path) -> Result<Skill> {
    let bytes = fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    if bytes.len() as u64 > MAX_IMPORT_BYTES {
        bail!("skill file is too large");
    }
    let file: SkillFile =
        serde_json::from_slice(&bytes).context("skill file is not valid skill JSON")?;
    if file.version != VERSION {
        bail!("unknown or missing skill version");
    }
    let name = normalize_name(&file.name);
    if name.is_empty() || name != file.name {
        bail!("skill name must be a lowercase slug");
    }
    if file.prompt.trim().is_empty() {
        bail!("skill has an empty prompt");
    }
    let permissions = match file.permissions.as_deref() {
        None | Some("") => None,
        Some(mode) => Some(
            PermissionMode::parse(mode)
                .with_context(|| format!("unknown permission mode '{mode}'"))?,
        ),
    };
    Ok(Skill {
        name,
        description: file.description,
        tools: file.tools.filter(|tools| !tools.is_empty()),
        allow: file.allow,
        permissions,
        prompt: file.prompt,
        path: path.to_path_buf(),
    })
}

/// Installs a validated skill into `root/<name>/SKILL.md`, refusing to replace
/// an existing directory unless `replace` is set.
pub fn install(skill: &Skill, root: &Path, replace: bool) -> Result<PathBuf> {
    let dir = root.join(&skill.name);
    if dir.exists() && !replace {
        bail!("a skill named '{}' already exists", skill.name);
    }
    fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let text = render_skill(skill);
    let path = dir.join(SKILL_FILE);
    atomic::write_atomic(&path, text.as_bytes())
        .with_context(|| format!("cannot write {}", path.display()))?;
    Ok(path)
}

fn render_skill(skill: &Skill) -> String {
    let mut text = String::from("---\n");
    text.push_str(&format!("name: {}\n", skill.name));
    if !skill.description.is_empty() {
        text.push_str(&format!("description: {}\n", skill.description));
    }
    if let Some(tools) = &skill.tools {
        text.push_str(&format!("tools: [{}]\n", tools.join(", ")));
    }
    if !skill.allow.is_empty() {
        let quoted: Vec<String> = skill
            .allow
            .iter()
            .map(|pattern| format!("\"{pattern}\""))
            .collect();
        text.push_str(&format!("allow: [{}]\n", quoted.join(", ")));
    }
    if let Some(mode) = skill.permissions {
        text.push_str(&format!("permissions: {}\n", mode.as_str()));
    }
    text.push_str("---\n");
    text.push_str(&skill.prompt);
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::temp_dir;

    fn write_skill(root: &Path, slug: &str, body: &str) -> PathBuf {
        let dir = root.join(slug);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(SKILL_FILE);
        fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn parses_front_matter_lists_and_prompt() {
        let path = Path::new("review/SKILL.md");
        let skill = parse_skill(
            "---\nname: review-rust\ndescription: \"Rust review\"\ntools: [bash, read_file]\nallow: [\"git diff*\", \"cargo *\"]\npermissions: excluded\n---\nReview this diff.\n",
            path,
        )
        .unwrap();
        assert_eq!(skill.name, "review-rust");
        assert_eq!(skill.description, "Rust review");
        assert_eq!(
            skill.tools.as_deref(),
            Some(&["bash".to_owned(), "read_file".to_owned()][..])
        );
        assert_eq!(skill.allow, vec!["git diff*", "cargo *"]);
        assert_eq!(skill.permissions, Some(PermissionMode::Excluded));
        assert_eq!(skill.prompt, "Review this diff.");
    }

    #[test]
    fn rejects_missing_front_matter_and_prompt() {
        assert!(parse_skill("just text", Path::new("x/SKILL.md")).is_err());
        assert!(parse_skill("---\nname: x\n---\n", Path::new("x/SKILL.md")).is_err());
        assert!(parse_skill(
            "---\nname: ../escape\n---\nprompt\n",
            Path::new("x/SKILL.md")
        )
        .is_err());
    }

    #[test]
    fn wildcard_patterns_match_command_prefixes() {
        assert!(wildcard_match("git diff*", "git diff --stat"));
        assert!(wildcard_match("cargo *", "cargo test"));
        assert!(wildcard_match("*", "anything"));
        assert!(!wildcard_match("git diff*", "git status"));
        assert!(!wildcard_match("cargo t?st", "cargo toast"));
        assert!(wildcard_match("cargo t?st", "cargo test"));
    }

    #[test]
    fn a_project_skill_overrides_a_user_skill_with_the_same_name() {
        let root = temp_dir("skills");
        let user = root.join("user");
        let project = root.join("project");
        write_skill(
            &user,
            "review",
            "---\nname: review\ndescription: user\n---\nuser prompt\n",
        );
        write_skill(
            &project,
            "review",
            "---\nname: review\ndescription: project\n---\nproject prompt\n",
        );
        let store = SkillStore::from_roots(&[user, project]);
        let skill = store.get("review").unwrap();
        assert_eq!(skill.description, "project");
        assert_eq!(skill.prompt, "project prompt");
    }

    #[test]
    fn export_and_import_roundtrip_a_skill() {
        let root = temp_dir("skills-io");
        let path = write_skill(
            &root,
            "review",
            "---\nname: review\ndescription: Rust review\ntools: [bash]\nallow: [\"cargo *\"]\n---\nReview it.\n",
        );
        let skill = load_skill(&path).unwrap();
        let exported = root.join("review.json");
        export(&skill, &exported).unwrap();
        let imported = read_import(&exported).unwrap();
        assert_eq!(imported.name, skill.name);
        assert_eq!(imported.tools, skill.tools);
        assert_eq!(imported.allow, skill.allow);
        assert_eq!(imported.prompt, skill.prompt);

        let target = root.join("installed");
        install(&imported, &target, false).unwrap();
        let written = fs::read_to_string(target.join("review").join(SKILL_FILE)).unwrap();
        let reparsed = parse_skill(&written, &target.join("review").join(SKILL_FILE)).unwrap();
        assert_eq!(reparsed.prompt, skill.prompt);
        assert_eq!(reparsed.allow, skill.allow);
    }

    #[test]
    fn a_skill_cannot_widen_the_permission_mode() {
        // `allow` only permits cargo; the skill's own `allow` mode still
        // refuses cargo, so the skill is narrower than the global override.
        let strict = Skill {
            name: "review".into(),
            description: String::new(),
            tools: None,
            allow: Vec::new(),
            permissions: Some(PermissionMode::Allow),
            prompt: "review".into(),
            path: PathBuf::new(),
        };
        assert!(!strict.permits_command("cargo test"));

        let patterns = Skill {
            name: "review".into(),
            description: String::new(),
            tools: None,
            allow: vec!["cargo *".into()],
            permissions: Some(PermissionMode::Excluded),
            prompt: "review".into(),
            path: PathBuf::new(),
        };
        assert!(patterns.permits_command("cargo test"));
        assert!(!patterns.permits_command("rm -rf target"));
        assert!(patterns.allows_tool("bash"));
    }

    #[test]
    fn a_tool_allowlist_filters_schemas() {
        let skill = Skill {
            name: "review".into(),
            description: String::new(),
            tools: Some(vec!["bash".into()]),
            allow: Vec::new(),
            permissions: None,
            prompt: "review".into(),
            path: PathBuf::new(),
        };
        assert!(skill.allows_tool("bash"));
        assert!(!skill.allows_tool("spawn_subagent"));
    }
}
