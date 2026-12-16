use nextty_agent_core::{ModelSettings, Options};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    io::{self, ErrorKind},
    path::PathBuf,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabStyle {
    Angled,
    Flat,
}

#[derive(Debug, PartialEq)]
pub struct Config {
    pub font_family: Cow<'static, str>,
    pub font_size_px: f32,
    pub foreground: u32,
    pub background: u32,
    pub background_opacity: f32,
    pub tab_bar_opacity: f32,
    pub tab_style: TabStyle,
    pub history_limit_bytes: u64,
    pub agent: AgentConfig,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentConfig {
    pub base_url: Option<String>,
    pub key_file: Option<PathBuf>,
    pub model: String,
    pub profile: Option<String>,
    pub max_retries: u8,
    pub auto_compact_tokens: u64,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            base_url: None,
            key_file: None,
            model: String::new(),
            profile: None,
            max_retries: 3,
            auto_compact_tokens: nextty_agent_core::DEFAULT_AUTO_COMPACT_TOKENS,
        }
    }
}

impl AgentConfig {
    pub fn options(&self, root: PathBuf, settings: ModelSettings) -> Options {
        Options {
            root,
            profile: self.profile.clone(),
            base_url: self.base_url.clone(),
            key_file: self.key_file.clone(),
            max_retries: self.max_retries,
            auto_compact_tokens: self.auto_compact_tokens,
            settings,
            remote: None,
            resume: None,
            workspace: None,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            font_family: "CodeNewRoman Nerd Font Mono".into(),
            font_size_px: 17.,
            foreground: 0xcccccc,
            background: 0x202020,
            background_opacity: 1.,
            tab_bar_opacity: 0.7,
            tab_style: TabStyle::Angled,
            history_limit_bytes: 1 << 30,
            agent: AgentConfig::default(),
        }
    }
}

/// `$variable`, else `fallback` in the home directory.
fn xdg_directory(variable: &str, fallback: &str) -> Option<PathBuf> {
    let path = std::env::var_os(variable).filter(|path| !path.is_empty());
    path.map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(fallback)))
}

pub(crate) fn cache_directory() -> Option<PathBuf> {
    xdg_directory("XDG_CACHE_HOME", ".cache").map(|root| root.join("nextty"))
}

impl Config {
    pub fn load(path: Option<PathBuf>) -> io::Result<Self> {
        let explicit = path.is_some();
        let path = match path {
            Some(path) => path,
            None => xdg_directory("XDG_CONFIG_HOME", ".config")
                .ok_or_else(|| {
                    io::Error::other("HOME is not set; specify a configuration with --config PATH")
                })?
                .join("nextty/config.toml"),
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if !explicit && error.kind() == ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => {
                return Err(io::Error::new(
                    error.kind(),
                    format!("read {}: {error}", path.display()),
                ));
            }
        };
        Self::parse(&text).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("configuration {}: {error}", path.display()),
            )
        })
    }

    pub fn parse(text: &str) -> io::Result<Self> {
        let mut config = Self::default();
        for (index, line) in text.lines().enumerate() {
            let line = line.trim();
            if !line.is_empty() && !line.starts_with('#') {
                config
                    .set(line)
                    .map_err(|error| io::Error::other(format!("line {}: {error}", index + 1)))?;
            }
        }
        Ok(config)
    }

    fn set(&mut self, line: &str) -> io::Result<()> {
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| io::Error::other("expected key = value"))?;
        let (key, value) = (key.trim(), value.trim());
        let (value, quoted) = if let Some(quote @ ('\'' | '"')) = value.chars().next() {
            let (content, rest) = value[1..]
                .split_once(quote)
                .ok_or_else(|| io::Error::other("unterminated string"))?;
            let rest = rest.trim_start();
            if !rest.is_empty() && !rest.starts_with('#') {
                return Err(io::Error::other("unexpected text after quoted string"));
            }
            (content, true)
        } else {
            (value.split('#').next().unwrap().trim(), false)
        };
        let string = || {
            if quoted {
                Ok(value)
            } else {
                Err(io::Error::other("expected a quoted string"))
            }
        };
        let optional = || string().map(|s| (!s.is_empty()).then(|| s.to_owned()));
        match key {
            "font_family" => self.font_family = string()?.to_owned().into(),
            "agent_base_url" => self.agent.base_url = optional()?,
            "agent_key_file" => {
                let path = PathBuf::from(string()?);
                if !path.is_absolute() {
                    return Err(io::Error::other("agent_key_file must be an absolute path"));
                }
                self.agent.key_file = Some(path);
            }
            "agent_model" => self.agent.model = string()?.to_owned(),
            "agent_profile" => self.agent.profile = optional()?,
            "agent_auto_compact_tokens" => {
                let tokens = number(key, value)?;
                if quoted || tokens == 0 {
                    return Err(io::Error::other(
                        "agent_auto_compact_tokens must be a positive integer",
                    ));
                }
                self.agent.auto_compact_tokens = tokens;
            }
            "agent_max_retries" => {
                let retries = number(key, value)?;
                if quoted || retries > 10 {
                    return Err(io::Error::other(
                        "agent_max_retries must be an integer from 0 to 10",
                    ));
                }
                self.agent.max_retries = retries;
            }
            "font_size_px" => self.font_size_px = number(key, value)?,
            "background_opacity" => self.background_opacity = number(key, value)?,
            "tab_bar_opacity" => self.tab_bar_opacity = number(key, value)?,
            "history_limit_bytes" => self.history_limit_bytes = number(key, value)?,
            "tab_style" => {
                self.tab_style = match string()? {
                    "angled" => TabStyle::Angled,
                    "flat" => TabStyle::Flat,
                    _ => return Err(io::Error::other("tab_style must be angled or flat")),
                }
            }
            "foreground" | "background" => {
                let color = string()?
                    .strip_prefix('#')
                    .filter(|digits| digits.len() == 6)
                    .and_then(|digits| u32::from_str_radix(digits, 16).ok())
                    .ok_or_else(|| io::Error::other("color must be a string in #RRGGBB format"))?;
                if key == "foreground" {
                    self.foreground = color;
                } else {
                    self.background = color;
                }
            }
            _ => {
                return Err(io::Error::other(format!(
                    "unknown configuration field {key:?}"
                )));
            }
        }
        Ok(())
    }
}

fn number<T: std::str::FromStr<Err: std::fmt::Display>>(key: &str, value: &str) -> io::Result<T> {
    value
        .replace('_', "")
        .parse()
        .map_err(|error| io::Error::other(format!("{key}: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_and_documented_syntax() {
        let example = Config::parse(include_str!("../nextty.example.toml")).unwrap();
        assert_eq!(example, Config::default());
        let config = Config::parse(
            "font_family = 'mono space' # font\r\nforeground = \"#abcdef\" # color\n\n# comment\nagent_base_url = \"https://example.test/#fragment\"\nfont_size_px = 20\nhistory_limit_bytes = 1_000\n",
        )
        .unwrap();
        assert_eq!(config.font_family, "mono space");
        assert_eq!(config.foreground, 0xabcdef);
        assert_eq!(config.background, Config::default().background);
        assert_eq!(
            config.agent.base_url.as_deref(),
            Some("https://example.test/#fragment")
        );
        for key in ["base_url", "model"] {
            assert!(Config::parse(&format!("{key} = 'old'")).is_err());
        }
        assert_eq!(config.font_size_px, 20.);
        assert_eq!(config.history_limit_bytes, 1000);
    }

    #[test]
    fn context_threshold_is_a_positive_token_count() {
        let config = Config::parse("agent_auto_compact_tokens = 48_000").unwrap();
        assert_eq!(Config::default().agent.auto_compact_tokens, 800_000);
        assert_eq!(config.agent.auto_compact_tokens, 48_000);
        for value in ["0", "-1", "0.5", "'800000'", "800k"] {
            assert!(Config::parse(&format!("agent_auto_compact_tokens = {value}")).is_err());
        }
    }

    #[test]
    fn retries_are_optional_and_bounded() {
        assert_eq!(Config::default().agent.max_retries, 3);
        for value in [0, 1, 10] {
            let config = Config::parse(&format!("agent_max_retries = {value}")).unwrap();
            assert_eq!(config.agent.max_retries, value);
        }
        for value in ["-1", "11", "1.5", "'2'"] {
            assert!(Config::parse(&format!("agent_max_retries = {value}")).is_err());
        }
    }

    #[test]
    fn explicit_missing_path_preserves_io_error() {
        let path = std::env::temp_dir()
            .join(format!("nextty-config-missing-{}", std::process::id()))
            .join("config.toml");
        let error = Config::load(Some(path.clone())).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound);
        assert!(error.to_string().contains(&path.display().to_string()));
    }
}
