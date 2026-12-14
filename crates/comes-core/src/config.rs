use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use comes_llm::ModelConfig;
use serde::{Deserialize, Serialize};

use crate::handoff::HandoffConfig;
use crate::{CoreError, Result};

/// Domyślny plik tworzony przy pierwszym uruchomieniu. Trzymany jako tekst,
/// żeby zachować komentarze.
pub const DEFAULT_CONFIG: &str = r#"# Konfiguracja COMES.

# Alias modelu używanego, gdy polecenie nie wskaże innego.
default_model = "local"

[user]
# Twoja nazwa w grafie. Fakty o Tobie są dołączane do każdego zapytania.
name = "Adrian"

[context]
# Górny limit kontekstu z grafu wysyłanego do modelu, w tokenach (szacunkowo).
max_tokens = 400
max_nodes = 12
max_hops = 2

# Lokalny model przez demona Ollama. Dane nie opuszczają maszyny.
[models.local]
provider = "ollama"
model = "qwen3.8"
# base_url = "http://localhost:11434/v1"
# Modele z rozumowaniem: ile namysłu przed odpowiedzią ("none", "low", "medium", "high"). Mniej to szybciej.
# effort = "low"

# Modele chmurowe. Dostają wyłącznie wycięty kontekst z grafu, a każde
# takie zapytanie jest zapisywane w outbound.log. Klucz API podajesz
# w zmiennej środowiskowej, nigdy w tym pliku.
[models.claude]
provider = "anthropic"
model = "claude-opus-5-5"
# Gdy model odmówi odpowiedzi, API ponawia zapytanie na modelu zastępczym.
fallbacks = true
# api_key_env = "ANTHROPIC_API_KEY"

# [models.gemini]
# provider = "gemini"
# model = "<nazwa modelu Gemini>"
# api_key_env = "GEMINI_API_KEY"

# Dowolne chmurowe API zgodne z OpenAI: OpenAI, OpenRouter, DeepSeek, Groq.
# [models.router]
# provider = "openai"
# model = "deepseek/deepseek-chat"
# base_url = "https://openrouter.ai/api/v1"   # bez base_url: api.openai.com
# api_key_env = "OPENROUTER_API_KEY"          # bez tego: OPENAI_API_KEY

# Inny lokalny serwer zgodny z OpenAI (LM Studio, llama.cpp). Dane nie opuszczają maszyny.
# [models.studio]
# provider = "local"
# model = "<nazwa modelu w LM Studio>"
# base_url = "http://localhost:1234/v1"

# Cele polecenia `comes handoff`. kind: "clipboard", "file" (wymaga path) albo "stdout".
# profile: "code" dla narzędzi piszących kod, "ui" dla budujących interfejs, "plain" bez opakowania.
[handoff.claude]
kind = "clipboard"
profile = "code"

[handoff.lovable]
kind = "clipboard"
profile = "ui"

[handoff.plik]
kind = "file"
profile = "plain"
path = "handoff.md"

# Polecenie `comes do`: który model dostaje proste pytania, a który trudne.
# Wpisanie tu modelu chmurowego oznacza, że takie pytania wychodzą poza maszynę.
[router]
fast = "local"
deep = "local"

# Rozmowa (`comes` bez argumentów).
[session]
# Ile ostatnich wypowiedzi z sesji widzi model. Trwałą pamięcią pozostaje graf.
history_messages = 12
# Ile razy każdy model odpowiada w rozmowie model–model po jednej wiadomości od Ciebie.
ai_turns = 2

# Pamięć. Mały, szybki model czyta spis treści pamięci i wybiera, co pasuje do Twojej wypowiedzi
# (także po czasie: „wczoraj”, „ostatnio”), a po każdej turze zapisuje nowe fakty, zadania i decyzje
# oraz aktualizuje streszczenie rozmowy. Im szybszy model tutaj, tym mniej czekania.
[memory]
# Alias modelu pamięci. Bez tego wpisu używany jest router.fast, a potem default_model.
model = "local"
# Wybieranie kontekstu przez model pamięci. Wyłączone: samo wyszukiwanie po słowach.
scout = true
# Po tym czasie kontekst jest dobierany bez modelu pamięci.
scout_timeout_s = 8
# Automatyczny zapis faktów i streszczenia po każdej turze.
auto_extract = true
extract_timeout_s = 60

# System 1: szybkie decyzje przed uruchomieniem modelu. Reguły działają zawsze.
# Po ustawieniu base_url pytania, których reguły nie rozstrzygną, idą do modelu
# decyzyjnego (API w kształcie TypeSafe Jev: POST {base_url}/decisions).
[system1]
# base_url = "http://localhost:<port>/v1"
# model = "typesafe/jev"
# api_key_env = "SYSTEM1_API_KEY"
# Po tym czasie decyzja zapada bez modelu decyzyjnego.
timeout_ms = 200
# Poniżej tej pewności pytanie idzie do następnej warstwy.
confidence = 0.7

# Piaskownica: maszyna wirtualna UTM, w której COMES uruchamia kod, któremu nie ufa.
# Maszyna startuje w trybie jednorazowym, więc zmiany nie zostają na jej dysku.
# W gościu musi działać agent (QEMU guest agent albo narzędzia gościa UTM).
[sandbox]
# vm = "<nazwa albo UUID maszyny z UTM>"
# os = "linux"   # "linux", "macos" albo "windows"
# utmctl = "/Applications/UTM.app/Contents/MacOS/utmctl"
boot_timeout_s = 120
exec_timeout_s = 300

[privacy]
# Privacy Veil: przed wysyłką do modelu chmurowego sekrety, maile, adresy IP, nazwa użytkownika
# w ścieżkach i numery kart są podmieniane na znaczniki [VEIL:...], a w odpowiedzi przywracane.
# Liczba zamaskowanych wartości trafia do outbound.log (pole "veil"). Modele lokalne widzą oryginał.
veil = true

[toolforge]
# "confirm_diff" albo "full_auto_in_sandbox". ToolForge powstanie w Etapie 3.
autonomy = "confirm_diff"
"#;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub default_model: String,
    #[serde(default)]
    pub user: UserConfig,
    #[serde(default)]
    pub context: ContextConfig,
    #[serde(default)]
    pub models: BTreeMap<String, ModelConfig>,
    #[serde(default)]
    pub handoff: BTreeMap<String, HandoffConfig>,
    #[serde(default)]
    pub router: RouterConfig,
    #[serde(default)]
    pub session: SessionConfig,
    #[serde(default)]
    pub memory: MemoryConfig,
    #[serde(default)]
    pub system1: System1Config,
    #[serde(default)]
    /// Sekcja `[sandbox]`. Rdzeń jej nie interpretuje; należy do zamrożonego `comes-sandbox`.
    pub sandbox: toml::Table,
    #[serde(default)]
    pub toolforge: ToolForgeConfig,
    #[serde(default)]
    pub privacy: PrivacyConfig,
}

/// Sekcja `[privacy]`: ochrona danych wysyłanych do modeli chmurowych.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PrivacyConfig {
    /// Privacy Veil (`comes_llm::veil`): odwracalna pseudonimizacja zapytań do chmury.
    pub veil: bool,
}

impl Default for PrivacyConfig {
    fn default() -> Self {
        Self { veil: true }
    }
}

/// Sekcja `[session]`: ustawienia otwartej rozmowy.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SessionConfig {
    pub history_messages: usize,
    pub ai_turns: usize,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self { history_messages: 12, ai_turns: 2 }
    }
}

/// Sekcja `[memory]`: mały model pamięci („hipokamp”).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct MemoryConfig {
    /// Alias modelu pamięci. Brak oznacza `router.fast`, a potem `default_model`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Czy model pamięci wybiera kontekst przed wypowiedzią.
    pub scout: bool,
    pub scout_timeout_s: u64,
    /// Czy po każdej turze model pamięci zapisuje fakty i streszczenie rozmowy.
    pub auto_extract: bool,
    pub extract_timeout_s: u64,
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self { model: None, scout: true, scout_timeout_s: 8, auto_extract: true, extract_timeout_s: 60 }
    }
}

/// Aliasy modeli dla routera. Brak wpisu oznacza `default_model`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouterConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deep: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct System1Config {
    /// Adres modelu decyzyjnego. Bez niego działają same reguły.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    pub timeout_ms: u64,
    pub confidence: f32,
}

impl Default for System1Config {
    fn default() -> Self {
        Self { base_url: None, model: "typesafe/jev".into(), api_key_env: None, timeout_ms: 200, confidence: 0.7 }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserConfig {
    #[serde(default)]
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ContextConfig {
    pub max_tokens: usize,
    pub max_nodes: usize,
    pub max_hops: u8,
}

impl Default for ContextConfig {
    fn default() -> Self {
        Self { max_tokens: 400, max_nodes: 12, max_hops: 2 }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Autonomy {
    #[default]
    ConfirmDiff,
    FullAutoInSandbox,
}

impl Autonomy {
    pub fn as_str(self) -> &'static str {
        match self {
            Autonomy::ConfirmDiff => "confirm_diff",
            Autonomy::FullAutoInSandbox => "full_auto_in_sandbox",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolForgeConfig {
    #[serde(default)]
    pub autonomy: Autonomy,
}

impl Config {
    pub fn parse(text: &str) -> Result<Self> {
        let config: Config = toml::from_str(text).map_err(|e| CoreError::Config(e.to_string()))?;
        if !config.models.contains_key(&config.default_model) {
            return Err(CoreError::Config(format!(
                "default_model = \"{}\", ale nie ma sekcji [models.{}]",
                config.default_model, config.default_model
            )));
        }
        for (name, target) in &config.handoff {
            target.validate(name)?;
        }
        for (key, alias) in [("fast", &config.router.fast), ("deep", &config.router.deep)] {
            if let Some(alias) = alias.as_ref().filter(|a| !config.models.contains_key(*a)) {
                return Err(CoreError::Config(format!(
                    "router.{key} = \"{alias}\", ale nie ma sekcji [models.{alias}]"
                )));
            }
        }
        let s1 = &config.system1;
        if !(0.0..=1.0).contains(&s1.confidence) || s1.timeout_ms == 0 {
            return Err(CoreError::Config(
                "[system1]: confidence musi być w zakresie od 0 do 1, a timeout_ms większy od zera".into(),
            ));
        }
        if let Some(alias) = config.memory.model.as_ref().filter(|a| !config.models.contains_key(*a)) {
            return Err(CoreError::Config(format!("memory.model = \"{alias}\", ale nie ma sekcji [models.{alias}]")));
        }
        if config.memory.scout_timeout_s == 0 || config.memory.extract_timeout_s == 0 {
            return Err(CoreError::Config("[memory]: limity czasu muszą być większe od zera".into()));
        }
        if config.session.ai_turns == 0 || config.session.ai_turns > 10 {
            return Err(CoreError::Config("[session]: ai_turns musi być w zakresie od 1 do 10".into()));
        }
        Ok(config)
    }

    /// Wczytuje plik. Gdy go nie ma, zapisuje domyślny.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text)
                .map_err(|e| CoreError::Config(format!("{}: {e}", path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::write(path, DEFAULT_CONFIG)?;
                Self::parse(DEFAULT_CONFIG)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Alias modelu pamięci: `memory.model`, potem `router.fast`, potem `default_model`.
    pub fn memory_model(&self) -> &str {
        self.memory.model.as_deref().or(self.router.fast.as_deref()).unwrap_or(&self.default_model)
    }

    /// Dopasowuje to, jak użytkownik nazwał model w rozmowie, do aliasu z konfiguracji.
    /// Kolejność: alias, nazwa modelu u dostawcy, te same słowa w innej kolejności,
    /// alias w odmianie („borysa” → „borys”).
    pub fn resolve_model(&self, spoken: &str) -> Option<&str> {
        let squash = |s: &str| s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>();
        let tokens = |s: &str| {
            let lower = s.to_lowercase();
            let mut t: Vec<String> =
                lower.split(|c: char| !c.is_alphanumeric()).filter(|t| !t.is_empty()).map(String::from).collect();
            t.sort();
            t
        };
        let want = squash(spoken);
        if want.is_empty() {
            return None;
        }
        let by = |test: &dyn Fn(&str, &ModelConfig) -> bool| {
            self.models.iter().find(|(alias, model)| test(alias, model)).map(|(alias, _)| alias.as_str())
        };
        by(&|alias, _| squash(alias) == want)
            .or_else(|| by(&|_, model| squash(&model.model) == want))
            .or_else(|| by(&|_, model| tokens(&model.model) == tokens(spoken)))
            .or_else(|| {
                by(&|alias, _| {
                    let alias = squash(alias);
                    alias.len() >= 3 && want.starts_with(&alias) && want.len() - alias.len() <= 3
                })
            })
    }

    pub fn model(&self, alias: Option<&str>) -> Result<(&str, &ModelConfig)> {
        let alias = alias.unwrap_or(&self.default_model);
        self.models
            .get_key_value(alias)
            .map(|(k, v)| (k.as_str(), v))
            .ok_or_else(|| {
                let known: Vec<&str> = self.models.keys().map(String::as_str).collect();
                CoreError::Config(format!(
                    "nieznany alias modelu \"{alias}\" (dostępne: {})",
                    known.join(", ")
                ))
            })
    }
}

/// Katalog danych COMES: `$COMES_HOME` albo standardowy katalog aplikacji.
pub fn default_home() -> Result<PathBuf> {
    if let Some(home) = std::env::var_os("COMES_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(home));
    }
    let user_home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| CoreError::Config("brak zmiennej HOME; ustaw COMES_HOME".into()))?;
    // Nowe instalacje używają ~/.comes. Wcześniejszy katalog zostaje w użyciu, jeśli już istnieje,
    // żeby nie rozdzielić pamięci na dwa miejsca.
    let current = user_home.join(".comes");
    let legacy = if cfg!(target_os = "macos") {
        user_home.join("Library/Application Support/comes")
    } else {
        user_home.join(".local/share/comes")
    };
    Ok(if !current.exists() && legacy.join("config.toml").exists() { legacy } else { current })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_parses() {
        let config = Config::parse(DEFAULT_CONFIG).unwrap();
        assert_eq!(config.default_model, "local");
        assert_eq!(config.user.name, "Adrian");
        assert_eq!(config.context, ContextConfig::default());
        assert_eq!(config.toolforge.autonomy, Autonomy::ConfirmDiff);
        assert!(!config.models["local"].provider.is_cloud());
        assert!(config.models["claude"].provider.is_cloud());
        assert!(config.models["claude"].fallbacks);
        let targets: Vec<&str> = config.handoff.keys().map(String::as_str).collect();
        assert_eq!(targets, ["claude", "lovable", "plik"]);
        assert_eq!(config.router.deep.as_deref(), Some("local"));
        assert_eq!(config.system1, System1Config::default());
        assert_eq!(config.memory, MemoryConfig { model: Some("local".into()), ..Default::default() });
        assert_eq!(config.memory_model(), "local");
        let no_memory = DEFAULT_CONFIG.replace("[memory]\n", "[memory]\n#").replace("model = \"local\"\n# Wybieranie", "\n# Wybieranie");
        assert_eq!(Config::parse(&no_memory).unwrap().memory_model(), "local", "bez wpisu: router.fast");
        let bad_memory = DEFAULT_CONFIG.replace("[memory]\n# Alias modelu pamięci. Bez tego wpisu używany jest router.fast, a potem default_model.\nmodel = \"local\"", "[memory]\nmodel = \"gpt\"");
        assert!(Config::parse(&bad_memory).unwrap_err().to_string().contains("memory.model"));
        assert_eq!(config.sandbox.get("boot_timeout_s").and_then(|v| v.as_integer()), Some(120));
        assert!(config.sandbox.get("vm").is_none());
    }

    #[test]
    fn rejects_unknown_keys_and_missing_default_model() {
        let err = Config::parse("default_model = \"x\"\n").unwrap_err();
        assert!(err.to_string().contains("[models.x]"));
        let typo = DEFAULT_CONFIG.replace("max_tokens = 400", "max_tokenz = 400");
        assert!(Config::parse(&typo).is_err());
        let bad = DEFAULT_CONFIG.replace("\"confirm_diff\"\n", "\"yolo\"\n");
        assert!(Config::parse(&bad).is_err());
        let bad_route = DEFAULT_CONFIG.replace("deep = \"local\"", "deep = \"gpt\"");
        assert!(Config::parse(&bad_route).unwrap_err().to_string().contains("router.deep"));
        let bad_s1 = DEFAULT_CONFIG.replace("confidence = 0.7", "confidence = 7");
        assert!(Config::parse(&bad_s1).is_err());
        // Starszy plik bez nowych sekcji nadal się wczytuje.
        let old = DEFAULT_CONFIG.split("# Polecenie `comes do`").next().unwrap();
        assert_eq!(Config::parse(old).unwrap().router, RouterConfig::default());
        let no_path = DEFAULT_CONFIG.replace("path = \"handoff.md\"\n", "");
        assert!(Config::parse(&no_path).unwrap_err().to_string().contains("[handoff.plik]"));
    }

    #[test]
    fn resolves_spoken_model_names() {
        let text = format!("{DEFAULT_CONFIG}\n[models.borys]\nprovider = \"anthropic\"\nmodel = \"claude-fable-5-2\"\n\
            [models.gemini]\nprovider = \"gemini\"\nmodel = \"gemini-4-argon\"\n");
        let config = Config::parse(&text).unwrap();
        for (spoken, alias) in [
            ("borys", Some("borys")),
            ("Borysa", Some("borys")),
            ("claude fable 5.2", Some("borys")),
            ("gemini argon 4", Some("gemini")),
            ("claude", Some("claude")),
            ("local", Some("local")),
            ("testy", None),
            ("", None),
        ] {
            assert_eq!(config.resolve_model(spoken), alias, "{spoken}");
        }
    }

    #[test]
    fn unknown_alias_lists_available_ones() {
        let config = Config::parse(DEFAULT_CONFIG).unwrap();
        assert_eq!(config.model(None).unwrap().0, "local");
        let err = config.model(Some("gpt")).unwrap_err().to_string();
        assert!(err.contains("claude, local"), "{err}");
    }
}
