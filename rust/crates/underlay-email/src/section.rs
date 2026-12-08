//! [`EmailManagerConfig`] from `[services.email]` (feature `config`).

use underlay_config::{EmailAdapterKind, EmailSection, SectionError, SmtpTlsMode};

use crate::{AdapterType, EmailAddress, EmailManagerConfig, SesConfig, SmtpConfig, TlsMode};

impl EmailManagerConfig {
    /// `default_from` is required, SMTP needs a host, and SMTP credentials
    /// come as a pair or not at all.
    pub fn from_section(section: &EmailSection) -> Result<Self, SectionError> {
        const FROM: &str = "services.email.default_from";
        let from = section
            .default_from
            .as_deref()
            .ok_or(SectionError::new(FROM, "required"))?;
        let from = EmailAddress::new(from)
            .map_err(|_| SectionError::new(FROM, "not a valid email address"))?;
        let adapter = match section.adapter {
            EmailAdapterKind::Noop => AdapterType::Noop,
            EmailAdapterKind::Smtp => AdapterType::Smtp(smtp(section)?),
            EmailAdapterKind::Ses => AdapterType::Ses(ses(section)),
        };
        Ok(Self::new(from, adapter))
    }
}

fn smtp(section: &EmailSection) -> Result<SmtpConfig, SectionError> {
    let host = section
        .smtp_host
        .as_deref()
        .ok_or(SectionError::new("services.email.smtp_host", "required"))?;
    let mut smtp = SmtpConfig::new(host)
        .with_port(section.smtp_port)
        .with_tls_mode(match section.smtp_tls {
            SmtpTlsMode::Required => TlsMode::Required,
            SmtpTlsMode::Opportunistic => TlsMode::Opportunistic,
            SmtpTlsMode::None => TlsMode::None,
        });
    match (&section.smtp_username, &section.smtp_password) {
        (Some(username), Some(password)) => {
            smtp = smtp.with_credentials(username, password.expose());
        }
        (None, None) => {}
        _ => {
            return Err(SectionError::new(
                "services.email.smtp_username",
                "set both SMTP_USERNAME and SMTP_PASSWORD, or neither",
            ))
        }
    }
    Ok(smtp)
}

/// An unset region keeps the [`SesConfig`] default.
fn ses(section: &EmailSection) -> SesConfig {
    let ses = match &section.ses_region {
        Some(region) => SesConfig::new(region),
        None => SesConfig::default(),
    };
    match &section.ses_configuration_set {
        Some(set) => ses.with_configuration_set(set),
        None => ses,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(adapter: EmailAdapterKind) -> EmailSection {
        let mut section = EmailSection::default();
        section.adapter = adapter;
        section.default_from = Some("noreply@acme.example".to_owned());
        section
    }

    #[test]
    fn maps_each_adapter() {
        let noop =
            EmailManagerConfig::from_section(&section(EmailAdapterKind::Noop)).expect("noop");
        assert_eq!(noop.adapter_type(), &AdapterType::Noop);

        let mut smtp_section = section(EmailAdapterKind::Smtp);
        smtp_section.smtp_host = Some("mail.internal".to_owned());
        smtp_section.smtp_port = 1025;
        smtp_section.smtp_tls = SmtpTlsMode::None;
        smtp_section.smtp_username = Some("mailer".to_owned());
        smtp_section.smtp_password = Some("password".into());
        let smtp = EmailManagerConfig::from_section(&smtp_section).expect("smtp");
        assert_eq!(
            smtp.adapter_type(),
            &AdapterType::Smtp(
                SmtpConfig::new("mail.internal")
                    .with_port(1025)
                    .with_tls_mode(TlsMode::None)
                    .with_credentials("mailer", "password")
            )
        );

        let mut ses_section = section(EmailAdapterKind::Ses);
        ses_section.ses_region = Some("eu-west-1".to_owned());
        ses_section.ses_configuration_set = Some("set".to_owned());
        let ses = EmailManagerConfig::from_section(&ses_section).expect("ses");
        assert_eq!(
            ses.adapter_type(),
            &AdapterType::Ses(SesConfig::new("eu-west-1").with_configuration_set("set"))
        );
    }

    #[test]
    fn rejects_incomplete_sections() {
        let key = |section: &EmailSection| {
            EmailManagerConfig::from_section(section)
                .expect_err("incomplete")
                .key()
        };
        assert_eq!(key(&EmailSection::default()), "services.email.default_from");

        let mut smtp = section(EmailAdapterKind::Smtp);
        assert_eq!(key(&smtp), "services.email.smtp_host");
        smtp.smtp_host = Some("mail.internal".to_owned());
        smtp.smtp_username = Some("mailer".to_owned());
        assert_eq!(key(&smtp), "services.email.smtp_username");
    }
}
