//! Embeddings: the [`Embedder`] port, its OpenRouter implementation and the
//! deterministic fake (spec 06 §2).

use std::future::Future;
use std::pin::Pin;

use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::openrouter::OpenRouterClient;

/// Inputs one embeddings request may carry (spec 06 §2).
pub const MAX_EMBED_BATCH: usize = 64;

/// The embedding cache key of spec 06 §0: `sha256(aspect text)`, stored in
/// `embedding.text_hash` next to the model.
///
/// Vectors are looked up by the text, not by the issue: the same aspect text
/// (across issues, or after an edit that left that aspect alone) is embedded
/// once.
pub fn text_hash(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    hex::encode(hasher.finalize())
}

/// Boxed future returned by [`Embedder::embed`]; the trait stays object-safe
/// so the pipeline can take a `&dyn Embedder`.
pub type EmbedFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<Vec<f32>>>> + Send + 'a>>;

/// Turns texts into L2-normalized vectors (spec 06 §2).
///
/// Adapter (GoF): the pipeline depends on this port, the composition root
/// injects [`OpenRouterEmbedder`] (or [`FakeEmbedder`] for tests and
/// offline runs). The model name is part of the port because the stored
/// `embedding` rows record which model produced them.
///
/// Implementations return one unit vector per input, in input order. Callers
/// chunk their inputs into [`MAX_EMBED_BATCH`]-sized requests and keep at most
/// four of them in flight (spec 06 §2); the pipeline does both.
pub trait Embedder: Send + Sync {
    /// The embedding model (stored with every vector).
    fn model(&self) -> &str;

    /// Embed one request's worth of inputs (`≤ MAX_EMBED_BATCH`).
    fn embed<'a>(&'a self, inputs: &'a [String]) -> EmbedFuture<'a>;
}

/// The real embedder: one `POST /embeddings` per batch, nothing more.
pub struct OpenRouterEmbedder {
    client: OpenRouterClient,
    model: String,
}

impl OpenRouterEmbedder {
    /// An embedder asking `model` through `client`.
    pub fn new(client: OpenRouterClient, model: impl Into<String>) -> Self {
        Self {
            client,
            model: model.into(),
        }
    }
}

impl Embedder for OpenRouterEmbedder {
    fn model(&self) -> &str {
        &self.model
    }

    fn embed<'a>(&'a self, inputs: &'a [String]) -> EmbedFuture<'a> {
        Box::pin(async move {
            if inputs.len() > MAX_EMBED_BATCH {
                return Err(Error::BatchTooLarge {
                    inputs: inputs.len(),
                    max: MAX_EMBED_BATCH,
                });
            }
            if inputs.is_empty() {
                return Ok(Vec::new());
            }
            let mut vectors = self.client.embeddings(&self.model, inputs).await?;
            for vector in &mut vectors {
                l2_normalize(vector)?;
            }
            Ok(vectors)
        })
    }
}

/// The model name stored by [`FakeEmbedder`].
pub const FAKE_EMBEDDER_DIM: usize = 64;

/// A deterministic, offline embedder (spec 06 §2: tests and offline dev
/// runs).
///
/// Every text is hashed word by word into a fixed-size bag of words (feature
/// hashing), damped with `1 + ln(tf)` and L2-normalized. Two texts that share
/// vocabulary therefore get similar vectors, which is what makes the fake
/// useful for the kNN tests, and the same text always gets the same vector.
#[derive(Debug, Clone)]
pub struct FakeEmbedder {
    dim: usize,
    model: String,
}

impl FakeEmbedder {
    /// A fake embedder of [`FAKE_EMBEDDER_DIM`] dimensions.
    pub fn new() -> Self {
        Self::with_dim(FAKE_EMBEDDER_DIM)
    }

    /// A fake embedder of `dim` dimensions.
    pub fn with_dim(dim: usize) -> Self {
        Self {
            dim,
            model: format!("fake/hash-bow-{dim}"),
        }
    }
}

impl Default for FakeEmbedder {
    fn default() -> Self {
        Self::new()
    }
}

impl Embedder for FakeEmbedder {
    fn model(&self) -> &str {
        &self.model
    }

    fn embed<'a>(&'a self, inputs: &'a [String]) -> EmbedFuture<'a> {
        Box::pin(async move {
            if inputs.len() > MAX_EMBED_BATCH {
                return Err(Error::BatchTooLarge {
                    inputs: inputs.len(),
                    max: MAX_EMBED_BATCH,
                });
            }
            let mut vectors = Vec::with_capacity(inputs.len());
            for input in inputs {
                let mut counts = vec![0u32; self.dim];
                for token in input
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|token| !token.is_empty())
                {
                    let bucket = (fnv1a(&token.to_lowercase()) % self.dim as u64) as usize;
                    counts[bucket] += 1;
                }
                let mut vector: Vec<f32> = counts
                    .into_iter()
                    .map(|count| {
                        if count == 0 {
                            0.0
                        } else {
                            1.0 + (count as f32).ln()
                        }
                    })
                    .collect();
                l2_normalize(&mut vector)?;
                vectors.push(vector);
            }
            Ok(vectors)
        })
    }
}

/// 64-bit FNV-1a.
fn fnv1a(token: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in token.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Scale `vector` to unit length, failing on a zero vector (its direction is
/// undefined, so a cosine against it is meaningless).
pub(crate) fn l2_normalize(vector: &mut [f32]) -> Result<()> {
    let norm = vector
        .iter()
        .map(|value| f64::from(*value) * f64::from(*value))
        .sum::<f64>()
        .sqrt();
    if norm <= 0.0 || !norm.is_finite() {
        return Err(Error::Model(format!(
            "cannot normalize a vector of norm {norm}"
        )));
    }
    for value in vector.iter_mut() {
        *value = (f64::from(*value) / norm) as f32;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fake_embedder_is_deterministic_and_normalized() {
        let embedder = FakeEmbedder::new();
        assert_eq!(embedder.model(), "fake/hash-bow-64");
        let inputs = vec!["the export button".to_owned(), "unrelated text".to_owned()];
        let first = embedder.embed(&inputs).await.expect("embed");
        let second = embedder.embed(&inputs).await.expect("embed again");
        assert_eq!(first, second);
        assert_eq!(first.len(), 2);
        for vector in &first {
            assert_eq!(vector.len(), 64);
            let norm: f32 = vector.iter().map(|value| value * value).sum();
            assert!((norm - 1.0).abs() < 1e-5, "norm {norm}");
        }
    }

    #[tokio::test]
    async fn fake_embedder_similarity_follows_the_vocabulary() {
        let embedder = FakeEmbedder::new();
        let near = embedder
            .embed(&["export the csv export button".to_owned()])
            .await
            .expect("embed");
        let close = embedder
            .embed(&["export the csv file".to_owned()])
            .await
            .expect("embed");
        let far = embedder
            .embed(&["banana milkshake recipe".to_owned()])
            .await
            .expect("embed");
        let cosine = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
        assert!(cosine(&near[0], &close[0]) > cosine(&near[0], &far[0]));
        assert!(cosine(&near[0], &close[0]) > 0.5);
        assert!(cosine(&near[0], &far[0]) < 0.2);
    }

    #[tokio::test]
    async fn empty_input_is_no_request() {
        let embedder = FakeEmbedder::new();
        assert!(embedder.embed(&[]).await.expect("embed").is_empty());
    }

    #[tokio::test]
    async fn oversized_batches_are_refused() {
        let embedder = FakeEmbedder::new();
        let inputs = vec!["text".to_owned(); MAX_EMBED_BATCH + 1];
        let error = embedder.embed(&inputs).await.expect_err("too many inputs");
        assert!(matches!(error, Error::BatchTooLarge { .. }));
    }

    #[test]
    fn normalizing_a_zero_vector_fails() {
        let mut vector = vec![0.0f32; 4];
        assert!(l2_normalize(&mut vector).is_err());
    }
}
