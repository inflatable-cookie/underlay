//! Stripe's webhook signature.
//!
//! The header can also carry a signing secret and other debugging entries, so
//! it is never stored, logged or put in an error.

use underlay_core::secret::HmacSecret;

/// How far a signature's time may be from ours, either way.
pub(crate) const TOLERANCE_SECS: i64 = 5 * 60;

/// Stripe sends one for each secret in use. More than this is not Stripe.
const MAX_SIGNATURES: usize = 16;

/// Which of the secrets signed this body, by index. Empty means refuse it.
///
/// Every secret is tried, so the time taken does not say which one matched.
pub(crate) fn signed_by(header: &str, body: &[u8], secrets: &[HmacSecret], now: i64) -> Vec<usize> {
    let Some((time, signatures)) = parse(header) else {
        return Vec::new();
    };
    // Digits only, so what was signed is exactly what is checked for age.
    let recent = time
        .parse::<i64>()
        .is_ok_and(|time| now.abs_diff(time) <= TOLERANCE_SECS.unsigned_abs());
    let matched: Vec<usize> = secrets
        .iter()
        .enumerate()
        .filter(|(_, secret)| secret.verify_any(&[time.as_bytes(), b".", body], &signatures))
        .map(|(index, _)| index)
        .collect();
    if recent {
        matched
    } else {
        Vec::new()
    }
}

/// The time and every `v1` signature. Any other entry is ignored.
fn parse(header: &str) -> Option<(&str, Vec<[u8; 32]>)> {
    let mut time = None;
    let mut signatures = Vec::new();
    for entry in header.split(',') {
        match entry.trim().split_once('=') {
            Some(("t", value)) => {
                let digits = !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit());
                // Two times would leave it open which one was signed.
                if !digits || time.replace(value).is_some() {
                    return None;
                }
            }
            Some(("v1", value)) => {
                if signatures.len() == MAX_SIGNATURES {
                    return None;
                }
                signatures.extend(from_hex(value));
            }
            _ => {}
        }
    }
    (!signatures.is_empty()).then_some((time?, signatures))
}

fn from_hex(text: &str) -> Option<[u8; 32]> {
    let text = text.as_bytes();
    if text.len() != 64 {
        return None;
    }
    let mut bytes = [0; 32];
    for (byte, pair) in bytes.iter_mut().zip(text.as_chunks::<2>().0) {
        let digit = |digit: u8| char::from(digit).to_digit(16);
        *byte = u8::try_from(digit(pair[0])? * 16 + digit(pair[1])?).ok()?;
    }
    Some(bytes)
}
