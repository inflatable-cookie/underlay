//! `underlay-privacy-draft`: print a first register for the database in
//! `DATABASE_URL`, leaving out what Underlay already registers. It reads the
//! catalogue and changes nothing.

use sqlx::{Connection, PgConnection};
use underlay_privacy::{draft, parts, Period, Register};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let url = std::env::var("DATABASE_URL").map_err(|_| "set DATABASE_URL")?;
    // A draft prints no period of theirs, so any will do.
    let any = Period::Days(1);
    let underlay = vec![
        parts::sqlx_migrations(),
        parts::sign_in(any),
        parts::profile(),
        parts::messages(any),
        parts::payments_with_subscriptions(),
        parts::jobs(any),
        parts::events(any),
        parts::errors(any),
        parts::privacy(any),
    ];
    let mut conn = PgConnection::connect(&url).await?;
    print!("{}", draft(&mut conn, &Register::new(underlay)).await?);
    Ok(())
}
