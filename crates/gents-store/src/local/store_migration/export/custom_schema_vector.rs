use std::fmt::Write as _;

use schema::{IndexDescription, VectorAlgorithm, VectorIndexDescription, VectorIndexMaintenance};

use crate::graphql::escape_graphql_string;
use crate::local::store_migration::{Result, StoreMigrationError};

fn custom_err(collection: &str, reason: impl Into<String>) -> StoreMigrationError {
    StoreMigrationError::CustomCollection {
        collection: collection.to_owned(),
        reason: reason.into(),
    }
}

fn checked_sample_bytes(collection: &str, index_name: &str, sample_bytes: u64) -> Result<u32> {
    u32::try_from(sample_bytes).map_err(|_| {
        custom_err(
            collection,
            format!(
                "vector index {index_name} sampleBytes {sample_bytes} exceeds SDL 32-bit integer limit"
            ),
        )
    })
}

pub(super) fn render_vector_index_directive(
    collection: &str,
    index: &IndexDescription,
    desc: &VectorIndexDescription,
) -> Result<String> {
    if desc.dimensions == 0 {
        return Err(custom_err(
            collection,
            format!(
                "vector index {} must set dimensions greater than zero",
                index.name
            ),
        ));
    }
    let metric = desc.metric.as_str();
    let algo_block = match desc.algorithm {
        VectorAlgorithm::Flat => format!("flat: {{metric: {metric}}}"),
        VectorAlgorithm::Hnsw => {
            let p = desc.hnsw.unwrap_or_default();
            format!(
                "hnsw: {{metric: {metric}, M: {}, efConstruction: {}, efSearch: {}}}",
                p.m, p.ef_construction, p.ef_search
            )
        }
        VectorAlgorithm::IvfPq => {
            let p = desc.ivfpq.unwrap_or_default();
            let sample = checked_sample_bytes(collection, &index.name, p.sample_bytes)?;
            format!(
                "ivfpq: {{metric: {metric}, nlist: {}, nprobe: {}, m: {}, sampleBytes: {sample}, rerank: {}}}",
                p.nlist, p.nprobe, p.m, p.rerank
            )
        }
        VectorAlgorithm::IvfFlat => {
            let p = desc.ivfflat.unwrap_or_default();
            let sample = checked_sample_bytes(collection, &index.name, p.sample_bytes)?;
            format!(
                "ivfflat: {{metric: {metric}, nlist: {}, nprobe: {}, sampleBytes: {sample}}}",
                p.nlist, p.nprobe
            )
        }
        VectorAlgorithm::Ssg => {
            let p = desc.ssg.unwrap_or_default();
            format!(
                "ssg: {{metric: {metric}, R: {}, angle: {}, pool: {}}}",
                p.r, p.angle, p.pool
            )
        }
        VectorAlgorithm::DiskAnn => {
            let p = desc.diskann.unwrap_or_default();
            let sample = checked_sample_bytes(collection, &index.name, p.sample_bytes)?;
            format!(
                "diskann: {{metric: {metric}, R: {}, lBuild: {}, lSearch: {}, alphaPercent: {}, m: {}, sampleBytes: {sample}, residentCodes: {}, codesOnly: {}}}",
                p.r, p.l_build, p.l_search, p.alpha_percent, p.m, p.resident_codes, p.codes_only
            )
        }
    };

    let mut out = String::from(" @index(");
    if !index.name.is_empty() {
        let _ = write!(out, "name: \"{}\", ", escape_graphql_string(&index.name));
    }
    let _ = write!(
        out,
        "vector: {{dimensions: {}, {algo_block}, maintenance: {}",
        desc.dimensions,
        desc.maintenance.as_str()
    );
    if desc.maintenance == VectorIndexMaintenance::Deferred {
        if let Some(deferred) = desc.deferred {
            let _ = write!(
                out,
                ", deferred: {{pendingLimit: {}}}",
                deferred.pending_limit
            );
        }
    }
    out.push_str("})");
    Ok(out)
}
