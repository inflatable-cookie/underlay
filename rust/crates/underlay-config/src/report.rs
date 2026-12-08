use std::fmt;

/// One configuration problem. Messages never contain configured values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigIssue {
    subject: String,
    message: String,
}

impl ConfigIssue {
    /// The config path, env var or file at fault.
    pub fn subject(&self) -> &str {
        &self.subject
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for ConfigIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.subject, self.message)
    }
}

/// Collects problems while a config loads. Append only: an app can add checks
/// but cannot remove a shared one.
#[derive(Debug, Default)]
pub struct Report {
    errors: Vec<ConfigIssue>,
    warnings: Vec<String>,
}

impl Report {
    /// Record a failure. `subject` names the config path or env var; keep
    /// values out of `message`.
    pub fn error(&mut self, subject: impl Into<String>, message: impl Into<String>) {
        let issue = ConfigIssue {
            subject: subject.into(),
            message: message.into(),
        };
        if !self.errors.contains(&issue) {
            self.errors.push(issue);
        }
    }

    pub fn warn(&mut self, message: impl Into<String>) {
        let message = message.into();
        if !self.warnings.contains(&message) {
            self.warnings.push(message);
        }
    }

    pub(crate) fn has_errors(&self) -> bool {
        !self.errors.is_empty()
    }

    /// Emit warnings and split into the success or failure outcome. Warnings
    /// go to stderr because config loads before tracing is initialised.
    pub(crate) fn finish(self) -> Result<Vec<String>, ConfigReport> {
        for warning in &self.warnings {
            eprintln!("warning: config: {warning}");
        }
        if self.errors.is_empty() {
            Ok(self.warnings)
        } else {
            Err(ConfigReport {
                errors: self.errors,
                warnings: self.warnings,
            })
        }
    }

    pub(crate) fn into_failure(self) -> ConfigReport {
        for warning in &self.warnings {
            eprintln!("warning: config: {warning}");
        }
        ConfigReport {
            errors: self.errors,
            warnings: self.warnings,
        }
    }
}

/// Every failure found by one load.
#[derive(Debug, Clone)]
pub struct ConfigReport {
    errors: Vec<ConfigIssue>,
    warnings: Vec<String>,
}

impl ConfigReport {
    pub fn errors(&self) -> &[ConfigIssue] {
        &self.errors
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
}

impl fmt::Display for ConfigReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid configuration ({} problem(s))",
            self.errors.len()
        )?;
        for issue in &self.errors {
            write!(f, "\n  - {issue}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ConfigReport {}
