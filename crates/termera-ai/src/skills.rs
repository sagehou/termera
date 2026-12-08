// SPDX-License-Identifier: GPL-3.0-only

//! Owner-scoped Skills and the prompt library.
//!
//! A skill narrows the tools an agent may use and adds bounded instructions to
//! the system message. A prompt template substitutes named values and refuses a
//! credential, because prompts become model context.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Mutex,
};

use termera_domain::{Error, Owner};

use crate::{
    bounded::bounded_text,
    redact::{contains_secret, detect_secrets},
    sync::lock,
    tools::{ToolName, valid_tool_name},
};

/// Most skills one owner may store.
pub const MAX_SKILLS_PER_OWNER: usize = 32;
/// Longest skill instruction text.
pub const MAX_SKILL_INSTRUCTIONS_CHARS: usize = 8_192;
/// Longest skill name.
pub const MAX_SKILL_NAME_CHARS: usize = 64;
/// Longest skill description.
pub const MAX_SKILL_DESCRIPTION_CHARS: usize = 240;
/// Most tools one skill may allow.
pub const MAX_SKILL_TOOLS: usize = 32;
/// Most prompts one owner may store.
pub const MAX_PROMPTS_PER_OWNER: usize = 64;
/// Longest prompt body.
pub const MAX_PROMPT_BODY_CHARS: usize = 4_096;
/// Longest rendered prompt.
pub const MAX_RENDERED_PROMPT_CHARS: usize = 16_384;
/// Most variables one prompt may declare.
pub const MAX_PROMPT_VARIABLES: usize = 16;
/// Longest value substituted into a prompt.
pub const MAX_PROMPT_VALUE_CHARS: usize = 1_024;

/// A validated skill identifier.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SkillId(String);

impl SkillId {
    pub fn new(text: &str) -> Result<Self, Error> {
        if !valid_tool_name(text) {
            return Err(Error::InvalidInput);
        }
        Ok(Self(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A reusable instruction set with an optional tool allowlist.
#[derive(Clone, Debug, PartialEq)]
pub struct Skill {
    id: SkillId,
    name: String,
    description: String,
    instructions: String,
    allowed_tools: Vec<ToolName>,
    version: u32,
}

impl Skill {
    pub fn new(id: &str, name: &str, instructions: &str) -> Result<Self, Error> {
        let id = SkillId::new(id)?;
        let name = bounded_text(name, MAX_SKILL_NAME_CHARS);
        if name.trim().is_empty() {
            return Err(Error::InvalidInput);
        }
        let instructions = bounded_text(instructions, MAX_SKILL_INSTRUCTIONS_CHARS);
        if instructions.trim().is_empty() {
            return Err(Error::InvalidInput);
        }
        if contains_secret(&name) || contains_secret(&instructions) {
            return Err(Error::PermissionDenied);
        }
        Ok(Self {
            id,
            name,
            description: String::new(),
            instructions,
            allowed_tools: Vec::new(),
            version: 1,
        })
    }

    pub fn with_description(mut self, description: &str) -> Result<Self, Error> {
        let description = bounded_text(description, MAX_SKILL_DESCRIPTION_CHARS);
        if contains_secret(&description) {
            return Err(Error::PermissionDenied);
        }
        self.description = description;
        Ok(self)
    }

    pub fn with_allowed_tools(mut self, tools: &[&str]) -> Result<Self, Error> {
        if tools.len() > MAX_SKILL_TOOLS {
            return Err(Error::ResourceExhausted);
        }
        let mut seen: BTreeSet<ToolName> = BTreeSet::new();
        let mut allowed = Vec::new();
        for tool in tools {
            let name = ToolName::new(tool)?;
            if seen.insert(name.clone()) {
                allowed.push(name);
            }
        }
        self.allowed_tools = allowed;
        Ok(self)
    }

    pub fn with_version(mut self, version: u32) -> Result<Self, Error> {
        if version == 0 {
            return Err(Error::InvalidInput);
        }
        self.version = version;
        Ok(self)
    }

    pub fn id(&self) -> &SkillId {
        &self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn description(&self) -> &str {
        &self.description
    }

    pub fn instructions(&self) -> &str {
        &self.instructions
    }

    pub fn allowed_tools(&self) -> impl Iterator<Item = &ToolName> + '_ {
        self.allowed_tools.iter()
    }

    pub const fn version(&self) -> u32 {
        self.version
    }

    /// A skill with no allowlist does not narrow the granted tool set.
    pub fn allows(&self, tool: &str) -> bool {
        self.allowed_tools.is_empty() || self.allowed_tools.iter().any(|name| name.as_str() == tool)
    }
}

/// Owner-scoped skill storage.
#[derive(Debug, Default)]
pub struct SkillRegistry {
    skills: Mutex<HashMap<Owner, BTreeMap<SkillId, Skill>>>,
}

impl SkillRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn install(&self, owner: Owner, skill: Skill) -> Result<(), Error> {
        let mut skills = lock(&self.skills);
        let owned = skills.entry(owner).or_default();
        if !owned.contains_key(skill.id()) && owned.len() >= MAX_SKILLS_PER_OWNER {
            return Err(Error::ResourceExhausted);
        }
        let _ = owned.insert(skill.id().clone(), skill);
        Ok(())
    }

    pub fn get(&self, owner: Owner, id: &SkillId) -> Option<Skill> {
        lock(&self.skills)
            .get(&owner)
            .and_then(|skills| skills.get(id))
            .cloned()
    }

    pub fn find(&self, owner: Owner, id: &str) -> Option<Skill> {
        let id = SkillId::new(id).ok()?;
        self.get(owner, &id)
    }

    pub fn list(&self, owner: Owner) -> Vec<Skill> {
        lock(&self.skills)
            .get(&owner)
            .map(|skills| skills.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn remove(&self, owner: Owner, id: &SkillId) -> Result<(), Error> {
        let mut skills = lock(&self.skills);
        match skills.get_mut(&owner).and_then(|owned| owned.remove(id)) {
            Some(_) => Ok(()),
            None => Err(Error::NotFound),
        }
    }
}

/// A validated prompt identifier.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PromptId(String);

impl PromptId {
    pub fn new(text: &str) -> Result<Self, Error> {
        if !valid_tool_name(text) {
            return Err(Error::InvalidInput);
        }
        Ok(Self(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A prompt with named values.
#[derive(Clone, Debug, PartialEq)]
pub struct PromptTemplate {
    id: PromptId,
    title: String,
    body: String,
    variables: Vec<String>,
}

impl PromptTemplate {
    pub fn new(id: &str, title: &str, body: &str) -> Result<Self, Error> {
        let id = PromptId::new(id)?;
        let title = bounded_text(title, MAX_SKILL_NAME_CHARS);
        let body = bounded_text(body, MAX_PROMPT_BODY_CHARS);
        if title.trim().is_empty() || body.trim().is_empty() {
            return Err(Error::InvalidInput);
        }
        if contains_secret(&title) || contains_secret(&body) {
            return Err(Error::PermissionDenied);
        }
        let mut variables = Vec::new();
        for variable in prompt_variables(&body) {
            if variables.len() >= MAX_PROMPT_VARIABLES {
                return Err(Error::ResourceExhausted);
            }
            if !variables.contains(&variable) {
                variables.push(variable);
            }
        }
        Ok(Self {
            id,
            title,
            body,
            variables,
        })
    }

    pub fn id(&self) -> &PromptId {
        &self.id
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn body(&self) -> &str {
        &self.body
    }

    pub fn variables(&self) -> &[String] {
        &self.variables
    }

    /// Substitute every declared value. A missing value or a credential is
    /// refused instead of being sent to a model.
    pub fn render(&self, values: &BTreeMap<String, String>) -> Result<String, Error> {
        let mut rendered = self.body.clone();
        for variable in &self.variables {
            let value = values.get(variable).ok_or(Error::InvalidInput)?;
            let value = bounded_text(value, MAX_PROMPT_VALUE_CHARS);
            if contains_secret(&value) {
                return Err(Error::PermissionDenied);
            }
            let mut pattern = String::from("{");
            pattern.push_str(variable);
            pattern.push('}');
            rendered = rendered.replace(&pattern, &value);
        }
        if rendered.len() > MAX_RENDERED_PROMPT_CHARS {
            return Err(Error::ResourceExhausted);
        }
        Ok(rendered)
    }
}

/// Owner-scoped prompt storage.
#[derive(Debug, Default)]
pub struct PromptLibrary {
    prompts: Mutex<HashMap<Owner, BTreeMap<PromptId, PromptTemplate>>>,
}

impl PromptLibrary {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn install(&self, owner: Owner, prompt: PromptTemplate) -> Result<(), Error> {
        let mut prompts = lock(&self.prompts);
        let owned = prompts.entry(owner).or_default();
        if !owned.contains_key(prompt.id()) && owned.len() >= MAX_PROMPTS_PER_OWNER {
            return Err(Error::ResourceExhausted);
        }
        let _ = owned.insert(prompt.id().clone(), prompt);
        Ok(())
    }

    pub fn get(&self, owner: Owner, id: &PromptId) -> Option<PromptTemplate> {
        lock(&self.prompts)
            .get(&owner)
            .and_then(|prompts| prompts.get(id))
            .cloned()
    }

    pub fn list(&self, owner: Owner) -> Vec<PromptTemplate> {
        lock(&self.prompts)
            .get(&owner)
            .map(|prompts| prompts.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn remove(&self, owner: Owner, id: &PromptId) -> Result<(), Error> {
        let mut prompts = lock(&self.prompts);
        match prompts.get_mut(&owner).and_then(|owned| owned.remove(id)) {
            Some(_) => Ok(()),
            None => Err(Error::NotFound),
        }
    }
}

/// The variable names referenced by a prompt body.
pub fn prompt_variables(body: &str) -> Vec<String> {
    let mut variables: Vec<String> = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find('{') {
        rest = &rest[start + 1..];
        let Some(end) = rest.find('}') else {
            break;
        };
        let name = &rest[..end];
        rest = &rest[end + 1..];
        if !valid_variable(name) {
            continue;
        }
        if !variables.iter().any(|existing| existing == name) {
            variables.push(name.to_owned());
        }
    }
    variables
}

fn valid_variable(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    name.len() <= 32
        && first.is_ascii_lowercase()
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

/// Redacted credential kinds found in a prompt body, for the settings view.
pub fn prompt_secret_kinds(body: &str) -> Vec<crate::redact::SecretKind> {
    detect_secrets(body)
}

#[cfg(test)]
mod tests {
    use termera_domain::{Owner, TenantId, UserId};

    use super::*;

    fn owner(user: u128) -> Owner {
        Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(user).unwrap(),
        }
    }

    #[test]
    fn skills_are_owner_scoped_and_narrow_tools() {
        let registry = SkillRegistry::new();
        let skill = Skill::new("deploy", "Deploy", "Explain the release steps.")
            .unwrap()
            .with_description("Release assistant")
            .unwrap()
            .with_allowed_tools(&["ssh.exec", "terminal.read"])
            .unwrap();
        assert!(skill.allows("ssh.exec"));
        assert!(!skill.allows("files.write"));
        registry.install(owner(1), skill.clone()).unwrap();
        assert!(registry.get(owner(1), skill.id()).is_some());
        assert!(registry.get(owner(2), skill.id()).is_none());
        assert_eq!(registry.list(owner(2)).len(), 0);
        assert_eq!(registry.remove(owner(2), skill.id()), Err(Error::NotFound));
        assert_eq!(registry.remove(owner(1), skill.id()), Ok(()));
        assert!(registry.find(owner(1), "deploy").is_none());
    }

    #[test]
    fn skills_validate_identity_and_bounds() {
        assert!(Skill::new("Deploy", "Deploy", "text").is_err());
        assert!(Skill::new("deploy", "", "text").is_err());
        assert!(Skill::new("deploy", "Deploy", "").is_err());
        assert!(
            Skill::new("deploy", "Deploy", "text")
                .unwrap()
                .with_allowed_tools(&["Bad Tool"])
                .is_err()
        );
        assert!(
            Skill::new("deploy", "Deploy", "text")
                .unwrap()
                .with_version(0)
                .is_err()
        );
    }

    #[test]
    fn skills_refuse_credentials_in_every_field() {
        assert_eq!(
            Skill::new("deploy", "Deploy", "api_key=hunter2"),
            Err(Error::PermissionDenied)
        );
        assert_eq!(
            Skill::new("deploy", "api_key=hunter2", "steps"),
            Err(Error::PermissionDenied)
        );
        assert_eq!(
            Skill::new("deploy", "Deploy", "steps")
                .unwrap()
                .with_description("api_key=hunter2"),
            Err(Error::PermissionDenied)
        );
    }

    #[test]
    fn prompts_render_declared_values_only() {
        let prompt = PromptTemplate::new(
            "review",
            "Review a change",
            "Review the change to {component} and list {count} risks.",
        )
        .unwrap();
        assert_eq!(
            prompt.variables().to_vec(),
            vec!["component".to_owned(), "count".to_owned()]
        );
        let mut values = BTreeMap::new();
        let _ = values.insert("component".to_owned(), "billing".to_owned());
        let _ = values.insert("count".to_owned(), "3".to_owned());
        assert_eq!(
            prompt.render(&values).unwrap(),
            "Review the change to billing and list 3 risks."
        );
        let mut missing = BTreeMap::new();
        let _ = missing.insert("component".to_owned(), "billing".to_owned());
        assert_eq!(prompt.render(&missing), Err(Error::InvalidInput));
    }

    #[test]
    fn prompts_refuse_credentials() {
        assert_eq!(
            PromptTemplate::new("bad", "Bad", "use api_key=hunter2"),
            Err(Error::PermissionDenied)
        );
        let prompt = PromptTemplate::new("review", "Review", "Review {component}.").unwrap();
        let mut values = BTreeMap::new();
        let _ = values.insert("component".to_owned(), "api_key=hunter2".to_owned());
        assert_eq!(prompt.render(&values), Err(Error::PermissionDenied));
    }

    #[test]
    fn prompt_variables_ignore_unknown_forms() {
        assert_eq!(
            prompt_variables("{one} {two} {NotValid} {} {three"),
            vec!["one".to_owned(), "two".to_owned()]
        );
    }
}
