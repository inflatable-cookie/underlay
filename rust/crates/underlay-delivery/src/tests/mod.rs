#[cfg(feature = "accounts")]
mod accounts;
mod address;
mod automations;
mod choices;
mod clicks;
mod consent;
mod database;
mod erasure;
mod events;
mod forgotten;
mod groups;
mod in_app;
mod keys;
mod killed;
mod lift;
mod links;
mod lists;
mod locks;
mod product;
mod refusals;
mod restore;
mod retention;
mod send;
mod source;
mod stops;
mod together;
mod totals;
mod words;

use underlay_email::EmailAddress;

use crate::{CanonicalAddress, HashKey, HashKeys, KeyUse};

fn canonical(address: &str) -> CanonicalAddress {
    CanonicalAddress::new(&EmailAddress::new(address).unwrap()).unwrap()
}

/// Three keys, one for each use. The secrets are 32 repeated letters.
fn settings() -> Vec<HashKey> {
    [
        ("address-1", KeyUse::Address, b'a'),
        ("dedupe-1", KeyUse::Dedupe, b'd'),
        ("event-1", KeyUse::Event, b'e'),
    ]
    .map(|(id, key_use, letter)| HashKey::new(id, key_use, vec![letter; 32]).unwrap())
    .to_vec()
}

fn held(extra: Option<HashKey>) -> HashKeys {
    HashKeys::new(settings().into_iter().chain(extra).collect()).unwrap()
}
