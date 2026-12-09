//! Versions of the interoperability contracts shared with TypeScript.

/// A compatibility epoch and its additive revision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContractVersion {
    /// Changes when an older consumer can no longer use the contract.
    pub epoch: u32,
    /// Increases for additive changes within this epoch.
    pub revision: u32,
}

impl ContractVersion {
    const fn supports(self, epoch: u32, requires: u32) -> bool {
        self.epoch == epoch && self.revision >= requires
    }
}

/// Wire contract provided by the Rust workspace.
pub const WIRE: ContractVersion = ContractVersion {
    epoch: 1,
    revision: 0,
};

/// Config contract provided by the Rust workspace.
pub const CONFIG: ContractVersion = ContractVersion {
    epoch: 1,
    revision: 1,
};

/// Assert that this workspace provides the wire contract a client requires.
///
/// Use this in a constant initializer to check a known client requirement at
/// compile time, or supply the client's epoch and minimum revision at runtime.
///
/// # Panics
///
/// Panics if the epochs differ or the client needs a newer revision.
pub const fn assert_wire_compatible(epoch: u32, requires: u32) {
    assert!(
        WIRE.supports(epoch, requires),
        "Underlay wire contract cannot satisfy the client's epoch and minimum revision"
    );
}

#[cfg(test)]
mod tests {
    use super::ContractVersion;

    #[test]
    fn newer_revisions_support_earlier_clients_in_the_same_epoch() {
        let server = ContractVersion {
            epoch: 2,
            revision: 3,
        };
        assert!(server.supports(2, 1));
        assert!(server.supports(2, 3));
        assert!(!server.supports(2, 4));
        assert!(!server.supports(1, 3));
        assert!(!server.supports(3, 3));
    }
}
