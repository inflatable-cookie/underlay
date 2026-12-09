mod audit;
mod context;
mod decision_memory;
mod drift;
mod errors;
mod integrity;
mod manifest;
mod oci;
mod pipeline;
mod plugin;
mod policy;
mod recovery;
mod run_store;
mod verification;
mod verification_rules;

pub use crate::migration::audit::{
    build_audit_artifact, AuditAction, AuditArtifact, AuditOutcome, AuditRecord,
};
pub use crate::migration::context::{
    AiThresholdPolicy, MigrationContext, PipelinePolicy, RunMetadata, StageMetadata,
};
pub use crate::migration::decision_memory::{
    build_decision_index, decision_fingerprint, effective_decision_for_fingerprint,
    evaluate_decision_reuse, merge_decision_indexes, parse_decision_index,
    parse_decision_journal_ndjson, provenance_chain_for_fingerprint, record_fingerprint,
    validate_decision_index, validate_decision_journal_record, validate_unresolved_decision_record,
    DecisionIndex, DecisionIndexEntry, DecisionInvalidationReason, DecisionProvenanceEvent,
    DecisionReuseEvaluation, RecordFingerprintInput,
};
pub use crate::migration::drift::{
    detect_drift_from_run, detect_drift_with_lineage, DecisionLineageInput, DriftCategorySummary,
    DriftDetectionReport, DriftIssue, DriftSeverity, DriftThresholds,
};
pub use crate::migration::errors::{FailureClass, MigrationError, MigrationResult};
pub use crate::migration::integrity::{
    build_integrity_artifact, evaluate_integrity_gate, IntegrityArtifact, IntegrityBlocker,
    IntegrityEvidence, IntegrityGateResult, IntegrityPolicy, IntegrityRunScope,
    SignatureEnforcementPhase,
};
pub use crate::migration::manifest::{
    AssetManifestItem, BundleManifest, DecisionPolicyConfig, ReplayContract, SourceTableManifest,
    StageManifest,
};
pub use crate::migration::oci::{
    validate_oci_bundle_layout, OciBundleConfig, OciBundleLayout, OciLayerDescriptor, OciLayerKind,
    OciSidecarDescriptor,
};
pub use crate::migration::pipeline::{
    AssetsStageOutput, DecideStageOutput, DecisionGovernanceIssue, DecisionInvalidationEvent,
    ExtractStageOutput, MaterializeStageOutput, MigrationOrchestrator, NormalizeStageOutput,
    PipelineRunReport, ResumeDiagnostics, StageName, TransformStageOutput, UnresolvedDecisionItem,
    VerifyStageOutput,
};
pub use crate::migration::plugin::{
    AssetResolution, AssetResolver, DecisionFingerprintInput, DecisionOutcome, DecisionProvenance,
    DecisionResolver, DecisionReusePolicy, LegacyRecordBatch, LegacySource, MaterializeResult,
    MigrationPlugin, NormalizedBatch, TransformBatch,
};
pub use crate::migration::policy::{
    evaluate_governance_policy, AccessControlPolicy, AccessControlRule, GovernanceComplianceReport,
    GovernancePolicy, PolicyIssue, PolicyOwner, PolicySeverity, RedactionPolicy, RetentionPolicy,
    RetentionRule,
};
pub use crate::migration::recovery::{
    recovery_advisories_from_run, recovery_advisory_from_error, RecoveryAdvisory,
};
pub use crate::migration::run_store::{
    DecisionJournalRecord, ResumeCheckpoint, RunStore, RunSummary, StageCheckpoint, StageSnapshot,
    UnresolvedDecisionRecord,
};
pub use crate::migration::verification::{
    build_verification_artifact, transform_checksum, verify_stage, VerificationArtifact,
    VerificationCheckResult, VerificationChecksumSection, VerificationInput,
    VerificationIntegrityGateSection, VerificationIssue, VerificationPromotionGate,
    VerificationReferentialIntegritySection, VerificationReport, VerificationRowCountSection,
    VerificationSeverity,
};
pub use crate::migration::verification_rules::{
    benchmark_verification_paths, evaluate_verification_rules, standard_verification_rules,
    CountExpectation, RuleEngineResult, VerificationBenchmarkResult, VerificationMetric,
    VerificationRule, VerificationRuleKind,
};

#[cfg(test)]
#[path = "tests/lib_tests.rs"]
mod tests;
