use crate::migration::DecisionFingerprintInput;

pub(in crate::migration::tests) fn decision_fingerprint_for(
    input: &DecisionFingerprintInput,
) -> String {
    crate::migration::decision_fingerprint(input).expect("decision fingerprint should encode")
}
