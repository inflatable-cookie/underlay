//! Where environment variables come from, and which names stand for which.

use std::collections::BTreeMap;

use crate::report::Report;

#[derive(Clone, Default)]
pub(crate) enum EnvSource {
    #[default]
    Process,
    Map(BTreeMap<String, String>),
}

pub(crate) struct EnvReader<'a> {
    source: &'a EnvSource,
    overrides: &'a BTreeMap<String, String>,
    /// `(deprecated name, canonical name)`, in priority order.
    aliases: Vec<(String, &'static str)>,
}

/// A set variable and the name it was found under.
pub(crate) struct Found {
    pub(crate) name: String,
    value: String,
}

impl Found {
    pub(crate) fn text(&self) -> &str {
        self.value.trim()
    }

    /// Secrets pass through verbatim apart from the newline a file-injected
    /// value tends to carry.
    pub(crate) fn secret(&self) -> &str {
        self.value.trim_matches(['\r', '\n'])
    }
}

impl<'a> EnvReader<'a> {
    pub(crate) fn new(
        source: &'a EnvSource,
        overrides: &'a BTreeMap<String, String>,
        aliases: Vec<(String, &'static str)>,
    ) -> Self {
        Self {
            source,
            overrides,
            aliases,
        }
    }

    /// True when `canonical` is set to a non-empty value, without recording
    /// diagnostics. Used for presence checks before the owning step reads it.
    pub(crate) fn is_set(&self, canonical: &str) -> bool {
        if let Some(value) = self.overrides.get(canonical) {
            return !value.trim().is_empty();
        }
        match self.source {
            EnvSource::Map(map) => map.get(canonical).is_some_and(|v| !v.trim().is_empty()),
            EnvSource::Process => std::env::var_os(canonical)
                .and_then(|v| v.into_string().ok())
                .is_some_and(|v| !v.trim().is_empty()),
        }
    }

    /// `canonical`, else its first set alias with a deprecation warning. An
    /// empty variable is unset.
    pub(crate) fn lookup(&self, canonical: &str, report: &mut Report) -> Option<Found> {
        if let Some(found) = self.read(canonical, report) {
            return Some(found);
        }
        for (alias, target) in &self.aliases {
            if *target == canonical {
                if let Some(found) = self.read(alias, report) {
                    report.warn(format!(
                        "{alias} is deprecated and will be removed in the next minor; set {canonical}"
                    ));
                    return Some(found);
                }
            }
        }
        None
    }

    fn read(&self, name: &str, report: &mut Report) -> Option<Found> {
        let value = if let Some(overridden) = self.overrides.get(name) {
            Some(overridden.clone())
        } else {
            match self.source {
                EnvSource::Map(map) => map.get(name).cloned(),
                EnvSource::Process => std::env::var_os(name).and_then(|value| {
                    value
                        .into_string()
                        .map_err(|_| report.error(name, "value is not valid UTF-8"))
                        .ok()
                }),
            }
        }?;
        (!value.trim().is_empty()).then(|| Found {
            name: name.to_owned(),
            value,
        })
    }
}

pub(crate) fn parse_bool(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

pub(crate) fn parse_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}
