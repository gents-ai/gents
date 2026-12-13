//! Bundled in-process multilingual embeddings for agent memory.
//!
//! The weights are `minishlab/blink-multilingual-64M-int8` (MIT), compiled into
//! the binary, so memory works with no network and no external service. The
//! model emits 256-dimensional normalized static embeddings.

use std::sync::{Arc, Mutex};

use model2vec_rs::model::StaticModel;

pub const MODEL_ID: &str = "minishlab/blink-multilingual-64M-int8";
pub const DIMENSIONS: usize = 256;

// Keep `include_bytes!` inside a private non-inlined function rather than a
// `const` or `static` item so rustc does not serialize the weights into `.rmeta`.
#[cfg(not(debug_assertions))]
#[inline(never)]
fn load_bundled_model() -> Result<StaticModel, EmbedError> {
    let config = include_bytes!("../assets/blink-multilingual-64M-int8/config.json");
    let tokenizer = include_bytes!("../assets/blink-multilingual-64M-int8/tokenizer.json");
    let weights = include_bytes!("../assets/blink-multilingual-64M-int8/model.safetensors");
    StaticModel::from_bytes(tokenizer, weights, config, None)
        .map_err(|error| EmbedError::Load(format!("{error:#}")))
}

#[cfg(debug_assertions)]
struct DebugAssets {
    tokenizer: Vec<u8>,
    weights: Vec<u8>,
    config: Vec<u8>,
}

#[cfg(debug_assertions)]
fn load_debug_assets() -> Result<DebugAssets, EmbedError> {
    let dir = resolve_debug_assets_dir()?;
    let read = |name: &str| {
        let path = dir.join(name);
        std::fs::read(&path)
            .map_err(|error| EmbedError::Load(format!("reading {}: {error}", path.display())))
    };
    Ok(DebugAssets {
        tokenizer: read("tokenizer.json")?,
        weights: read("model.safetensors")?,
        config: read("config.json")?,
    })
}

#[cfg(debug_assertions)]
fn resolve_debug_assets_dir() -> Result<std::path::PathBuf, EmbedError> {
    use std::path::{Path, PathBuf};

    const CRATE_REL: &str = "assets/blink-multilingual-64M-int8";
    const WORKSPACE_REL: &str = "crates/gents-memory-embed/assets/blink-multilingual-64M-int8";

    let has_weights = |dir: &Path| dir.join("model.safetensors").is_file();

    let harness_roots = ["NEXTEST_WORKSPACE_ROOT", "CARGO_MANIFEST_DIR"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from);
    let platform_roots = [
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf)),
        std::env::current_dir().ok(),
    ]
    .into_iter()
    .flatten();

    for root in harness_roots.chain(platform_roots) {
        let direct = root.join(CRATE_REL);
        if has_weights(&direct) {
            return Ok(direct);
        }
        for ancestor in root.ancestors() {
            let candidate = ancestor.join(WORKSPACE_REL);
            if has_weights(&candidate) {
                return Ok(candidate);
            }
        }
    }

    Err(EmbedError::Load(format!(
        "could not locate {WORKSPACE_REL}; run from the repository checkout or build in release mode"
    )))
}

#[derive(Debug, thiserror::Error)]
pub enum EmbedError {
    #[error("the bundled embedding model could not be loaded: {0}")]
    Load(String),
    #[error("the embedding worker did not finish: {0}")]
    Join(String),
}

#[derive(Clone)]
pub struct StaticEmbedder {
    model: Arc<Mutex<StaticModel>>,
}

impl StaticEmbedder {
    pub async fn load() -> Result<Self, EmbedError> {
        nuclei::task::spawn_blocking(|| {
            #[cfg(not(debug_assertions))]
            let model = load_bundled_model()?;
            #[cfg(debug_assertions)]
            let model = {
                let assets = load_debug_assets()?;
                StaticModel::from_bytes(&assets.tokenizer, &assets.weights, &assets.config, None)
                    .map_err(|error| EmbedError::Load(format!("{error:#}")))?
            };
            Ok(Self {
                model: Arc::new(Mutex::new(model)),
            })
        })
        .join()
        .await
        .map_err(|error| EmbedError::Join(error.to_string()))?
    }

    pub fn model_id(&self) -> &'static str {
        MODEL_ID
    }

    pub fn dimensions(&self) -> usize {
        DIMENSIONS
    }

    pub async fn embed(&self, texts: Vec<String>) -> Result<Vec<Vec<f32>>, EmbedError> {
        let model = Arc::clone(&self.model);
        nuclei::task::spawn_blocking(move || {
            let model = model
                .lock()
                .map_err(|error| EmbedError::Load(error.to_string()))?;
            Ok(model.encode(&texts))
        })
        .join()
        .await
        .map_err(|error| EmbedError::Join(error.to_string()))?
    }

    pub async fn embed_one(&self, text: impl Into<String>) -> Result<Vec<f32>, EmbedError> {
        let model = Arc::clone(&self.model);
        let text = text.into();
        nuclei::task::spawn_blocking(move || {
            let model = model
                .lock()
                .map_err(|error| EmbedError::Load(error.to_string()))?;
            Ok(model.encode_single(&text))
        })
        .join()
        .await
        .map_err(|error| EmbedError::Join(error.to_string()))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The message an agent and the log show says why, not only that, the
    /// model is missing: a development build run outside the checkout names
    /// the folder it looked for and the fix.
    #[test]
    fn a_model_that_cannot_load_says_why() {
        let error = EmbedError::Load(
            "could not locate crates/gents-memory-embed/assets/blink-multilingual-64M-int8; run from the repository checkout or build in release mode".into(),
        );
        let shown = error.to_string();
        assert!(
            shown.starts_with("the bundled embedding model could not be loaded: "),
            "{shown}"
        );
        assert!(shown.contains("build in release mode"), "{shown}");
        let join = EmbedError::Join("the task panicked".into()).to_string();
        assert!(join.ends_with(": the task panicked"), "{join}");
    }

    fn norm(vector: &[f32]) -> f32 {
        vector.iter().map(|value| value * value).sum::<f32>().sqrt()
    }

    #[nuclei::test]
    async fn bundled_model_embeds_normalized_multilingual_vectors() {
        let embedder = StaticEmbedder::load().await.expect("model loads");
        assert_eq!(embedder.model_id(), MODEL_ID);
        assert_eq!(embedder.dimensions(), DIMENSIONS);

        let first = embedder
            .embed_one("The release notes go to #eng-releases until the deploy is green.")
            .await
            .expect("one embedding");
        assert_eq!(first.len(), DIMENSIONS);
        assert!(first.iter().all(|value| value.is_finite()));
        assert!((norm(&first) - 1.0).abs() < 0.02, "norm {}", norm(&first));

        let batch = embedder
            .embed(vec![
                "Hallo wereld".to_owned(),
                "Bonjour le monde".to_owned(),
            ])
            .await
            .expect("batch");
        assert_eq!(batch.len(), 2);
        assert!(batch.iter().all(|vector| vector.len() == DIMENSIONS));
        assert!(batch[0] != batch[1]);
    }
}
