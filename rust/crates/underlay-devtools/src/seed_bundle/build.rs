use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::migration::{OciBundleConfig, OciBundleLayout, OciLayerKind};
use chrono::Utc;

use super::model::{SeedBundleBuildOptions, SeedBundleBuildReport, SeedManifest};
use super::package::{
    encode_payload, ensure_parent_dir, layer_descriptor, layer_descriptor_with_annotations,
    sha256_digest, BundlePackage, OCI_MANIFEST_MEDIA_TYPE, SEED_ARTIFACT_TYPE,
};
use crate::migration_bundle::MigrationBundleError;

pub fn seed_bundle_build(
    options: &SeedBundleBuildOptions,
) -> Result<SeedBundleBuildReport, MigrationBundleError> {
    if !options.source_dir().exists() {
        return Err(MigrationBundleError::InvalidInput(format!(
            "source directory does not exist: {}",
            options.source_dir().display()
        )));
    }

    let manifest_path = options.source_dir().join("manifest.json");
    if !manifest_path.exists() {
        return Err(MigrationBundleError::InvalidInput(format!(
            "no manifest.json in seed-bundle directory: {}",
            options.source_dir().display()
        )));
    }
    let manifest_bytes = std::fs::read(&manifest_path)?;
    let seed_manifest: SeedManifest = serde_json::from_slice(&manifest_bytes).map_err(|err| {
        MigrationBundleError::Validation(format!("invalid seed manifest.json: {err}"))
    })?;

    let sql_files = collect_sql_files(options.source_dir())?;
    if sql_files.is_empty() {
        return Err(MigrationBundleError::InvalidInput(format!(
            "no SQL files found in seed-bundle directory: {}",
            options.source_dir().display()
        )));
    }

    let config =
        OciBundleConfig::local_v1("underlay", format!("underlay-seed-{}", seed_manifest.name));

    let manifest_layer_payload = serde_json::to_vec(&serde_json::json!({
        "schema_version": config.schema_version(),
        "bundle_id": config.bundle_id(),
        "seed_bundle_name": seed_manifest.name,
        "seed_bundle_priority": seed_manifest.priority,
        "tables": seed_manifest.tables,
        "idempotent_strategy": seed_manifest.idempotent_strategy,
        "generated_at": seed_manifest.generated_at,
        "packaged_at": Utc::now().to_rfc3339(),
    }))
    .map_err(|err| MigrationBundleError::Validation(err.to_string()))?;

    let manifest_layer = layer_descriptor(
        OciLayerKind::Manifest,
        "application/vnd.underlay.seed.manifest.v1+json",
        &manifest_layer_payload,
    );

    let mut layers = vec![manifest_layer.clone()];
    let mut payloads = BTreeMap::new();
    payloads.insert(
        manifest_layer.digest.clone(),
        encode_payload(&manifest_layer_payload),
    );

    let mut total_sql_bytes: u64 = 0;
    let sql_file_count = sql_files.len();

    for (order, sql_path) in sql_files.iter().enumerate() {
        let sql_content = std::fs::read(sql_path)?;
        total_sql_bytes += sql_content.len() as u64;

        let filename = sql_path
            .file_name()
            .and_then(|f| f.to_str())
            .unwrap_or("unknown.sql")
            .to_string();

        let mut annotations = BTreeMap::new();
        annotations.insert("underlay.seed.file_name".to_string(), filename);
        annotations.insert("underlay.seed.apply_order".to_string(), order.to_string());

        let layer = layer_descriptor_with_annotations(
            OciLayerKind::DataChunk,
            "application/sql",
            &sql_content,
            annotations,
        );

        payloads.insert(layer.digest.clone(), encode_payload(&sql_content));
        layers.push(layer);
    }

    let layout = OciBundleLayout {
        artifact_type: SEED_ARTIFACT_TYPE.to_string(),
        media_type: OCI_MANIFEST_MEDIA_TYPE.to_string(),
        config,
        layers,
        sidecars: Vec::new(),
    };

    let package = BundlePackage {
        schema_version: "1".to_string(),
        layout,
        payloads,
    };

    ensure_parent_dir(options.output_file())?;
    let encoded = serde_json::to_vec_pretty(&package)
        .map_err(|err| MigrationBundleError::Validation(err.to_string()))?;
    std::fs::write(options.output_file(), &encoded)?;

    let bundle_digest = sha256_digest(&encoded);

    Ok(SeedBundleBuildReport {
        output_file: options.output_file().clone(),
        bundle_name: seed_manifest.name,
        artifact_type: SEED_ARTIFACT_TYPE.to_string(),
        layer_count: package.layout.layers.len(),
        bundle_digest,
        sql_file_count,
        total_sql_bytes,
    })
}

fn collect_sql_files(source_dir: &std::path::Path) -> Result<Vec<PathBuf>, MigrationBundleError> {
    let mut sql_files: Vec<PathBuf> = std::fs::read_dir(source_dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "sql"))
        .collect();
    sql_files.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    Ok(sql_files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn build_uses_neutral_source_and_seed_prefix() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time should be monotonic")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "underlay-seed-build-test_{}_{}",
            std::process::id(),
            nanos
        ));
        let source_dir = dir.join("source");
        std::fs::create_dir_all(&source_dir).expect("source dir should be created");
        std::fs::write(
            source_dir.join("manifest.json"),
            serde_json::json!({
                "schema_version": "1",
                "name": "test-seed",
                "priority": 10,
                "tables": ["example"],
                "idempotent_strategy": "delete_insert",
            })
            .to_string(),
        )
        .expect("manifest should be written");
        std::fs::write(source_dir.join("001_example.sql"), "SELECT 1;\n")
            .expect("sql file should be written");

        let output_file = dir.join("bundle.json");
        let report = seed_bundle_build(&SeedBundleBuildOptions::new(&source_dir, &output_file))
            .expect("seed bundle should build");
        assert_eq!(report.bundle_name, "test-seed");

        let package: serde_json::Value = serde_json::from_slice(
            &std::fs::read(&output_file).expect("bundle should be readable"),
        )
        .expect("bundle should be valid JSON");
        let config = &package["layout"]["config"];
        assert_eq!(config["source_system"], "underlay");
        assert_eq!(config["target_schema_version"], "underlay-seed-test-seed");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
