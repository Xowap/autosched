//! The regression methods of `docs/spec/06-estimation.md` §5: `prior`, `knn`
//! and `gbm`, behind one [`Regressor`] strategy.
//!
//! `prior` is the fixed size-hint table, `knn` a cosine-similarity
//! neighbourhood over the concatenated aspect embeddings, and `gbm` a
//! gradient-boosted tree ensemble over the feature vector (pure Rust:
//! `perpetual` is nightly-only, so this uses the `gbdt` fallback of the spec).

use gbdt::config::{Config, Loss};
use gbdt::decision_tree::{Data, DataVec};
use gbdt::gradient_boost::GBDT;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::features::{FeatureLayout, ModelInput};

/// Number of neighbours the kNN uses at most (spec 06 §5).
pub const KNN_NEIGHBOURS: usize = 7;

/// One training row: what the model sees and the `ln(hours)` label.
#[derive(Clone, Debug, PartialEq)]
pub struct TrainingRow {
    /// The features of the issue.
    pub input: ModelInput,
    /// `ln(worked_hours_split)` (spec 06 §3).
    pub y: f64,
}

/// What a model predicts about one issue, in log hours (spec 06 §5).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Prediction {
    /// `ln` of the predicted hours.
    pub mean_ln: f64,
    /// `ln` of the 10th percentile.
    pub p10_ln: f64,
    /// `ln` of the 90th percentile.
    pub p90_ln: f64,
}

impl Prediction {
    /// The predicted hours, `exp(mean_ln)` (spec 06 §5).
    pub fn mean_hours(&self) -> f64 {
        self.mean_ln.exp()
    }

    /// The 10th percentile in hours.
    pub fn p10_hours(&self) -> f64 {
        self.p10_ln.exp()
    }

    /// The 90th percentile in hours.
    pub fn p90_hours(&self) -> f64 {
        self.p90_ln.exp()
    }
}

/// The three methods of spec 06 §5.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Method {
    /// The fixed size-hint table, used when there is little history.
    Prior,
    /// Cosine kNN over the aspect embeddings.
    Knn,
    /// Gradient-boosted trees over the feature vector.
    Gbm,
}

impl Method {
    /// Every method, simplest first (the tie-break order of spec 06 §5).
    pub const ALL: [Method; 3] = [Method::Prior, Method::Knn, Method::Gbm];

    /// The name stored in `estimate.method` and `model_artifact.kind`.
    pub fn name(self) -> &'static str {
        match self {
            Method::Prior => "prior",
            Method::Knn => "knn",
            Method::Gbm => "gbm",
        }
    }

    /// Parse a stored method name.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|method| method.name() == name)
    }

    /// Fewest training rows the method is eligible with (spec 06 §5).
    pub fn min_samples(self) -> usize {
        match self {
            Method::Prior => 0,
            Method::Knn => 10,
            Method::Gbm => 40,
        }
    }

    /// Rank from the simplest to the most complex, for the tie-break of
    /// spec 06 §5.
    pub fn rank(self) -> u8 {
        match self {
            Method::Prior => 0,
            Method::Knn => 1,
            Method::Gbm => 2,
        }
    }
}

/// *Strategy* (GoF) over the regression methods: the pipeline fits and
/// predicts through this port, whichever method the cross-validation picked.
///
/// `fit` receives the [`FeatureLayout`] because a method may need to read a
/// named feature back out of the vector (the `prior` reads the `size_hint`
/// ordinal).
pub trait Regressor: Send + Sync {
    /// Which method this is.
    fn method(&self) -> Method;

    /// Learn from `rows`.
    fn fit(&mut self, rows: &[TrainingRow], layout: FeatureLayout) -> Result<()>;

    /// Predict one issue.
    fn predict(&self, input: &ModelInput) -> Result<Prediction>;
}

/// An empty [`ModelInput`] is never a real prediction input; the models fail
/// loudly rather than guessing.
fn empty_input() -> Error {
    Error::Model("the model was given an issue without features".to_owned())
}

/// The fixed size-hint table of spec 06 §5.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Prior {
    layout: FeatureLayout,
}

impl Prior {
    /// A prior model (nothing to learn).
    pub fn new() -> Self {
        Self {
            layout: FeatureLayout::new(0),
        }
    }
}

impl Default for Prior {
    fn default() -> Self {
        Self::new()
    }
}

impl Regressor for Prior {
    fn method(&self) -> Method {
        Method::Prior
    }

    fn fit(&mut self, _rows: &[TrainingRow], layout: FeatureLayout) -> Result<()> {
        self.layout = layout;
        Ok(())
    }

    fn predict(&self, input: &ModelInput) -> Result<Prediction> {
        let size = self.layout.size_hint(&input.features).ok_or_else(|| {
            Error::Model(
                "the prior needs the size_hint, which is not in the feature vector".to_owned(),
            )
        })?;
        Ok(prior_prediction(size.hours()))
    }
}

/// The `prior` prediction for a nominal number of hours: p10 = ÷2.5,
/// p90 = ×2.5 (spec 06 §5).
pub fn prior_prediction(hours: f64) -> Prediction {
    Prediction {
        mean_ln: hours.ln(),
        p10_ln: (hours / 2.5).ln(),
        p90_ln: (hours * 2.5).ln(),
    }
}

/// The Linear points mapping of spec 06 §5: 1→1h, 2→2h, 3→4h, 5→8h, 8→16h.
///
/// Points between two anchors are interpolated geometrically in log2 space
/// (the mapping itself doubles every three points), and points outside the
/// anchors are clamped to the nearest one.
pub fn points_hours(points: f64) -> f64 {
    const ANCHORS: [(f64, f64); 5] = [(1.0, 1.0), (2.0, 2.0), (3.0, 4.0), (5.0, 8.0), (8.0, 16.0)];
    if points <= ANCHORS[0].0 {
        return ANCHORS[0].1;
    }
    if points >= ANCHORS[ANCHORS.len() - 1].0 {
        return ANCHORS[ANCHORS.len() - 1].1;
    }
    for pair in ANCHORS.windows(2) {
        let (low_points, low_hours) = pair[0];
        let (high_points, high_hours) = pair[1];
        if points <= high_points {
            let fraction = (points - low_points) / (high_points - low_points);
            return f64::exp2(low_hours.log2() * (1.0 - fraction) + high_hours.log2() * fraction);
        }
    }
    ANCHORS[ANCHORS.len() - 1].1
}

/// The cosine kNN of spec 06 §5.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Knn {
    /// Concatenated aspect embeddings of the training issues.
    embeddings: Vec<Vec<f32>>,
    /// `ln(hours)` of each training issue.
    labels: Vec<f64>,
    /// Neighbours considered: `min(7, n)`.
    neighbours: usize,
}

impl Knn {
    /// An unfitted kNN.
    pub fn new() -> Self {
        Self {
            embeddings: Vec::new(),
            labels: Vec::new(),
            neighbours: 0,
        }
    }
}

impl Default for Knn {
    fn default() -> Self {
        Self::new()
    }
}

impl Regressor for Knn {
    fn method(&self) -> Method {
        Method::Knn
    }

    fn fit(&mut self, rows: &[TrainingRow], _layout: FeatureLayout) -> Result<()> {
        if rows.is_empty() {
            return Err(Error::Model(
                "the kNN needs at least one training row".to_owned(),
            ));
        }
        let dim = rows[0].input.embeddings.len();
        if dim == 0 {
            return Err(empty_input());
        }
        self.embeddings = Vec::with_capacity(rows.len());
        self.labels = Vec::with_capacity(rows.len());
        for row in rows {
            if row.input.embeddings.len() != dim {
                return Err(Error::Model(
                    "the training issues have different embedding dimensions".to_owned(),
                ));
            }
            self.embeddings.push(row.input.embeddings.clone());
            self.labels.push(row.y);
        }
        self.neighbours = rows.len().min(KNN_NEIGHBOURS);
        Ok(())
    }

    fn predict(&self, input: &ModelInput) -> Result<Prediction> {
        if self.embeddings.is_empty() {
            return Err(Error::Model("the kNN was not fitted".to_owned()));
        }
        if input.embeddings.is_empty() {
            return Err(empty_input());
        }

        let mut neighbours: Vec<(f64, f64)> = Vec::with_capacity(self.embeddings.len());
        for (embedding, label) in self.embeddings.iter().zip(&self.labels) {
            let similarity = cosine(&input.embeddings, embedding)?;
            neighbours.push((similarity, *label));
        }
        // Nearest first; equal similarities keep the training order, which
        // makes the prediction reproducible.
        neighbours.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        neighbours.truncate(self.neighbours);

        // A negative cosine is not evidence of similarity; when every
        // neighbour is orthogonal or opposed the weights degenerate to the
        // equal-weight case, which is the mean of the selected labels.
        let weights: Vec<f64> = neighbours
            .iter()
            .map(|(similarity, _)| similarity.max(0.0))
            .collect();
        let total: f64 = weights.iter().sum();
        let mean_ln = if total > 0.0 {
            neighbours
                .iter()
                .zip(&weights)
                .map(|((_, label), weight)| weight * label)
                .sum::<f64>()
                / total
        } else {
            neighbours.iter().map(|(_, label)| label).sum::<f64>() / neighbours.len() as f64
        };

        Ok(Prediction {
            mean_ln,
            p10_ln: weighted_quantile(&neighbours, &weights, 0.1),
            p90_ln: weighted_quantile(&neighbours, &weights, 0.9),
        })
    }
}

/// Cosine similarity of two vectors; fails on a zero vector or a length
/// mismatch.
pub fn cosine(a: &[f32], b: &[f32]) -> Result<f64> {
    if a.len() != b.len() {
        return Err(Error::Model(format!(
            "cosine between vectors of {} and {} values",
            a.len(),
            b.len()
        )));
    }
    let mut dot = 0.0f64;
    let mut norm_a = 0.0f64;
    let mut norm_b = 0.0f64;
    for (x, y) in a.iter().zip(b) {
        dot += f64::from(*x) * f64::from(*y);
        norm_a += f64::from(*x) * f64::from(*x);
        norm_b += f64::from(*y) * f64::from(*y);
    }
    if norm_a <= 0.0 || norm_b <= 0.0 {
        return Err(Error::Model("cosine with a zero vector".to_owned()));
    }
    Ok(dot / (norm_a.sqrt() * norm_b.sqrt()))
}

/// Weighted quantile of `(similarity, label)` neighbours: the label at which
/// the accumulated weight crosses `q`.
fn weighted_quantile(neighbours: &[(f64, f64)], weights: &[f64], q: f64) -> f64 {
    let total: f64 = weights.iter().sum();
    let mut sorted: Vec<(f64, f64)> = neighbours
        .iter()
        .zip(weights)
        .map(|((_, label), weight)| (*label, *weight))
        .collect();
    sorted.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    if total <= 0.0 {
        // Equal weights over the selected neighbours.
        let count = sorted.len() as f64;
        let target = ((count - 1.0) * q).round() as usize;
        return sorted[target.min(sorted.len() - 1)].0;
    }
    let mut accumulated = 0.0;
    for (label, weight) in &sorted {
        accumulated += weight;
        if accumulated >= q * total {
            return *label;
        }
    }
    sorted[sorted.len() - 1].0
}

/// The gradient-boosted trees of spec 06 §5.
///
/// The percentiles come from out-of-fold residuals: the model is retrained on
/// four fifths of the training rows and asked about the fifth, so the spread
/// of its mistakes is measured on data it has not seen.
#[derive(Serialize, Deserialize)]
pub struct Gbm {
    model: GBDT,
    p10_residual: f64,
    p90_residual: f64,
}

impl Gbm {
    /// Folds used for the out-of-fold residuals.
    const FOLDS: usize = 5;
    /// Trees of the ensemble.
    const ITERATIONS: usize = 30;
    /// Depth of one tree.
    const MAX_DEPTH: u32 = 3;
    /// Learning rate.
    const SHRINKAGE: f32 = 0.1;
    /// Smallest leaf.
    const MIN_LEAF_SIZE: usize = 2;

    /// The booster configuration shared by the fits.
    fn config(feature_size: usize) -> Config {
        let mut config = Config::new();
        config.feature_size = feature_size;
        config.max_depth = Self::MAX_DEPTH;
        config.iterations = Self::ITERATIONS;
        config.shrinkage = Self::SHRINKAGE;
        config.min_leaf_size = Self::MIN_LEAF_SIZE;
        config.loss = Loss::SquaredError;
        config
    }

    /// Train a booster on `rows`.
    fn train(rows: &[TrainingRow], feature_size: usize) -> GBDT {
        let mut data = to_data(rows);
        let mut model = GBDT::new(&Self::config(feature_size));
        model.fit(&mut data);
        model
    }
}

impl Regressor for Gbm {
    fn method(&self) -> Method {
        Method::Gbm
    }

    fn fit(&mut self, rows: &[TrainingRow], _layout: FeatureLayout) -> Result<()> {
        let feature_size = rows
            .first()
            .map(|row| row.input.features.len())
            .ok_or_else(|| Error::Model("the gbm needs at least one training row".to_owned()))?;
        if feature_size == 0 {
            return Err(Error::Model(
                "the gbm was given training rows without features".to_owned(),
            ));
        }
        if rows
            .iter()
            .any(|row| row.input.features.len() != feature_size)
        {
            return Err(Error::Model(
                "the training rows have different feature lengths".to_owned(),
            ));
        }

        let folds = Self::FOLDS.min(rows.len());
        let mut residuals: Vec<f64> = Vec::with_capacity(rows.len());
        for fold in 0..folds {
            let held_out: Vec<usize> = (0..rows.len()).filter(|i| i % folds == fold).collect();
            let train: Vec<TrainingRow> = rows
                .iter()
                .enumerate()
                .filter(|(i, _)| i % folds != fold)
                .map(|(_, row)| row.clone())
                .collect();
            if train.is_empty() || held_out.is_empty() {
                continue;
            }
            let model = Self::train(&train, feature_size);
            let held: Vec<TrainingRow> = held_out.iter().map(|i| rows[*i].clone()).collect();
            let predictions = model.predict(&to_data(&held));
            if predictions.len() != held.len() {
                return Err(Error::Model(format!(
                    "the booster answered {} of {} rows",
                    predictions.len(),
                    held.len()
                )));
            }
            for (row, prediction) in held.iter().zip(predictions) {
                residuals.push(row.y - f64::from(prediction));
            }
        }

        let mut sorted = residuals;
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        self.p10_residual = quantile(&sorted, 0.1);
        self.p90_residual = quantile(&sorted, 0.9);
        self.model = Self::train(rows, feature_size);
        Ok(())
    }

    fn predict(&self, input: &ModelInput) -> Result<Prediction> {
        if input.features.is_empty() {
            return Err(empty_input());
        }
        let data = to_data(&[TrainingRow {
            input: input.clone(),
            y: 0.0,
        }]);
        let mean_ln = self
            .model
            .predict(&data)
            .first()
            .map(|value| f64::from(*value))
            .ok_or_else(|| Error::Model("the booster answered nothing".to_owned()))?;
        Ok(Prediction {
            mean_ln,
            p10_ln: mean_ln + self.p10_residual,
            p90_ln: mean_ln + self.p90_residual,
        })
    }
}

/// Rows as the booster's samples.
fn to_data(rows: &[TrainingRow]) -> DataVec {
    rows.iter()
        .map(|row| {
            let features: Vec<f32> = row
                .input
                .features
                .iter()
                .map(|value| *value as f32)
                .collect();
            Data::new_training_data(features, 1.0, row.y as f32, Some(0.0))
        })
        .collect()
}

/// The `q` quantile of a sorted sample (linear interpolation between the two
/// neighbouring order statistics).
fn quantile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let position = q * (sorted.len() - 1) as f64;
    let low = position.floor() as usize;
    let high = position.ceil() as usize;
    let fraction = position - position.floor();
    sorted[low] * (1.0 - fraction) + sorted[high] * fraction
}

/// A fitted model: the method plus its parameters.
///
/// The enum exists (next to the [`Regressor`] trait) so the artefact can be
/// serialized back into concrete parameters: `gbdt::GBDT` has no `dyn` form,
/// and the rest of the pipeline only ever needs `fit`/`predict`.
#[derive(Serialize, Deserialize)]
pub enum FittedRegressor {
    /// The size-hint table.
    Prior(Prior),
    /// The cosine kNN.
    Knn(Knn),
    /// The gradient-boosted trees.
    Gbm(Gbm),
}

impl FittedRegressor {
    /// An unfitted regressor of `method`.
    pub fn new(method: Method) -> Self {
        match method {
            Method::Prior => FittedRegressor::Prior(Prior::new()),
            Method::Knn => FittedRegressor::Knn(Knn::new()),
            Method::Gbm => FittedRegressor::Gbm(Gbm {
                model: GBDT::new(&Gbm::config(1)),
                p10_residual: 0.0,
                p90_residual: 0.0,
            }),
        }
    }
}

impl Regressor for FittedRegressor {
    fn method(&self) -> Method {
        match self {
            FittedRegressor::Prior(model) => model.method(),
            FittedRegressor::Knn(model) => model.method(),
            FittedRegressor::Gbm(model) => model.method(),
        }
    }

    fn fit(&mut self, rows: &[TrainingRow], layout: FeatureLayout) -> Result<()> {
        match self {
            FittedRegressor::Prior(model) => model.fit(rows, layout),
            FittedRegressor::Knn(model) => model.fit(rows, layout),
            FittedRegressor::Gbm(model) => model.fit(rows, layout),
        }
    }

    fn predict(&self, input: &ModelInput) -> Result<Prediction> {
        match self {
            FittedRegressor::Prior(model) => model.predict(input),
            FittedRegressor::Knn(model) => model.predict(input),
            FittedRegressor::Gbm(model) => model.predict(input),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aspects::{SizeHint, Uncertainty};
    use crate::features::NumericInput;

    fn numeric(size_hint: SizeHint) -> NumericInput {
        NumericInput {
            description_chars: 120,
            children: 0,
            priority: 3,
            linear_estimate: None,
            size_hint,
            uncertainty: Uncertainty::Low,
            has_due_date: false,
            label_count: 0,
        }
    }

    fn layout() -> FeatureLayout {
        FeatureLayout::new(0)
    }

    fn input(size_hint: SizeHint) -> ModelInput {
        ModelInput {
            embeddings: vec![1.0, 0.0],
            features: numeric(size_hint).features().expect("features"),
        }
    }

    fn row(embedding: Vec<f32>, y: f64) -> TrainingRow {
        TrainingRow {
            input: ModelInput {
                embeddings: embedding,
                features: numeric(SizeHint::M).features().expect("features"),
            },
            y,
        }
    }

    #[test]
    fn method_names_and_eligibility_follow_the_spec() {
        assert_eq!(Method::Prior.name(), "prior");
        assert_eq!(Method::Knn.name(), "knn");
        assert_eq!(Method::Gbm.name(), "gbm");
        assert_eq!(Method::parse("gbm"), Some(Method::Gbm));
        assert_eq!(Method::parse("svm"), None);
        assert_eq!(Method::Prior.min_samples(), 0);
        assert_eq!(Method::Knn.min_samples(), 10);
        assert_eq!(Method::Gbm.min_samples(), 40);
        assert_eq!(Method::Prior.rank(), 0);
        assert_eq!(Method::Gbm.rank(), 2);
    }

    #[test]
    fn prior_reads_the_size_hint_out_of_the_features() {
        let mut prior = Prior::new();
        prior.fit(&[], layout()).expect("fit");
        let prediction = prior
            .predict(&input(SizeHint::L))
            .expect("predict")
            .mean_hours();
        assert!((prediction - 10.0).abs() < 1e-9);

        let prediction = prior.predict(&input(SizeHint::Xs)).expect("predict");
        assert!((prediction.mean_hours() - 0.5).abs() < 1e-9);
        assert!((prediction.p10_hours() - 0.2).abs() < 1e-9);
        assert!((prediction.p90_hours() - 1.25).abs() < 1e-9);

        let mut without = input(SizeHint::M);
        without.features.truncate(3);
        assert!(prior.predict(&without).is_err());
    }

    #[test]
    fn points_mapping_matches_the_spec_anchors() {
        assert_eq!(points_hours(1.0), 1.0);
        assert_eq!(points_hours(2.0), 2.0);
        assert_eq!(points_hours(3.0), 4.0);
        assert_eq!(points_hours(5.0), 8.0);
        assert_eq!(points_hours(8.0), 16.0);
        // Between the anchors: geometric interpolation (2 → 3 doubles twice
        // over three points, so 2.5 is ×√2).
        assert!((points_hours(2.5) - 2.0 * 2f64.sqrt()).abs() < 1e-9);
        // Outside: clamped.
        assert_eq!(points_hours(0.5), 1.0);
        assert_eq!(points_hours(13.0), 16.0);
    }

    #[test]
    fn knn_weights_by_similarity() {
        let mut knn = Knn::new();
        knn.fit(
            &[
                row(vec![1.0, 0.0], 1.0f64.ln()),
                row(vec![1.0, 0.0], 2.0f64.ln()),
                row(vec![0.0, 1.0], 100.0f64.ln()),
            ],
            layout(),
        )
        .expect("fit");
        let prediction = knn
            .predict(&ModelInput {
                embeddings: vec![1.0, 0.0],
                features: numeric(SizeHint::M).features().expect("features"),
            })
            .expect("predict");
        assert!(
            prediction.mean_hours() > 1.3 && prediction.mean_hours() < 1.7,
            "the orthogonal neighbour is down-weighted: {prediction:?}"
        );
        assert!(prediction.p10_ln <= prediction.mean_ln);
        assert!(prediction.mean_ln <= prediction.p90_ln);
    }

    #[test]
    fn knn_uses_at_most_seven_neighbours() {
        let rows: Vec<TrainingRow> = (0..20)
            .map(|i| {
                let mut embedding = vec![0.0f32; 4];
                embedding[i % 4] = 1.0;
                row(embedding, i as f64)
            })
            .collect();
        let mut knn = Knn::new();
        knn.fit(&rows, layout()).expect("fit");
        assert_eq!(knn.neighbours, KNN_NEIGHBOURS);

        // Only the four rows sharing a direction can matter, and the seventh
        // neighbour is out of reach: the mean stays inside the data range.
        let prediction = knn
            .predict(&ModelInput {
                embeddings: vec![1.0, 0.0, 0.0, 0.0],
                features: numeric(SizeHint::M).features().expect("features"),
            })
            .expect("predict");
        assert!(prediction.mean_ln >= 0.0 && prediction.mean_ln <= 19.0);
    }

    #[test]
    fn knn_weights_equal_similarities_equally() {
        let mut knn = Knn::new();
        knn.fit(
            &[
                row(vec![1.0, 0.0], 1.0f64.ln()),
                row(vec![0.0, 1.0], 3.0f64.ln()),
            ],
            layout(),
        )
        .expect("fit");
        let prediction = knn
            .predict(&ModelInput {
                embeddings: vec![1.0, 1.0],
                features: numeric(SizeHint::M).features().expect("features"),
            })
            .expect("predict");
        // Both cosines are equal, so the weighted mean is their mean too.
        let expected = (1.0f64.ln() + 3.0f64.ln()) / 2.0;
        assert!((prediction.mean_ln - expected).abs() < 1e-9);
    }

    #[test]
    fn knn_falls_back_to_equal_weights_when_all_neighbours_are_orthogonal() {
        let mut knn = Knn::new();
        knn.fit(
            &[
                row(vec![0.0, 1.0], 1.0f64.ln()),
                row(vec![0.0, -1.0], 3.0f64.ln()),
            ],
            layout(),
        )
        .expect("fit");
        let prediction = knn
            .predict(&ModelInput {
                embeddings: vec![1.0, 0.0],
                features: numeric(SizeHint::M).features().expect("features"),
            })
            .expect("predict");
        let expected = (1.0f64.ln() + 3.0f64.ln()) / 2.0;
        assert!((prediction.mean_ln - expected).abs() < 1e-9);
    }

    #[test]
    fn knn_validates_its_inputs() {
        let mut knn = Knn::new();
        assert!(knn.fit(&[], layout()).is_err());
        assert!(knn.predict(&input(SizeHint::M)).is_err(), "not fitted yet");
        assert!(
            knn.fit(&[row(vec![1.0, 0.0], 0.0), row(vec![1.0], 0.0)], layout())
                .is_err(),
            "ragged embeddings"
        );
        let mut empty = row(vec![1.0, 0.0], 0.0);
        empty.input.embeddings.clear();
        assert!(knn.fit(&[empty], layout()).is_err());
    }

    #[test]
    fn cosine_is_the_angle_between_two_vectors() {
        assert!((cosine(&[1.0, 0.0], &[1.0, 0.0]).expect("cosine") - 1.0).abs() < 1e-9);
        assert!((cosine(&[1.0, 0.0], &[0.0, 1.0]).expect("cosine")).abs() < 1e-9);
        assert!((cosine(&[1.0, 0.0], &[-1.0, 0.0]).expect("cosine") + 1.0).abs() < 1e-9);
        // Scale invariant.
        assert!((cosine(&[2.0, 0.0], &[5.0, 0.0]).expect("cosine") - 1.0).abs() < 1e-9);
        assert!(cosine(&[1.0], &[1.0, 0.0]).is_err());
        assert!(cosine(&[0.0, 0.0], &[1.0, 0.0]).is_err());
    }

    #[test]
    fn quantiles_interpolate() {
        let sorted = vec![1.0, 2.0, 3.0, 4.0, 5.0];
        assert!((quantile(&sorted, 0.0) - 1.0).abs() < 1e-9);
        assert!((quantile(&sorted, 0.5) - 3.0).abs() < 1e-9);
        assert!((quantile(&sorted, 1.0) - 5.0).abs() < 1e-9);
        assert!((quantile(&sorted, 0.25) - 2.0).abs() < 1e-9);
        assert_eq!(quantile(&[], 0.5), 0.0);
        assert_eq!(quantile(&[7.0], 0.5), 7.0);
    }

    fn gbm_rows(count: usize) -> Vec<TrainingRow> {
        (0..count)
            .map(|i| {
                let x = i as f64 / count as f64;
                TrainingRow {
                    input: ModelInput {
                        embeddings: vec![x as f32],
                        features: vec![x, (1.0 - x) * 3.0],
                    },
                    y: 1.0 + 2.0 * x,
                }
            })
            .collect()
    }

    #[test]
    fn gbm_learns_a_monotone_signal_and_keeps_its_intervals() {
        let rows = gbm_rows(60);
        let mut gbm = FittedRegressor::new(Method::Gbm);
        gbm.fit(&rows, FeatureLayout::new(0)).expect("fit");

        let low = gbm
            .predict(&ModelInput {
                embeddings: vec![0.0],
                features: vec![0.0, 3.0],
            })
            .expect("predict");
        let high = gbm
            .predict(&ModelInput {
                embeddings: vec![1.0],
                features: vec![1.0, 0.0],
            })
            .expect("predict");
        assert!(
            high.mean_ln > low.mean_ln + 1.0,
            "the signal is learned: {low:?} {high:?}"
        );
        assert!((low.mean_ln - 1.0).abs() < 0.3, "{low:?}");
        assert!((high.mean_ln - 3.0).abs() < 0.3, "{high:?}");
        for prediction in [low, high] {
            assert!(prediction.p10_ln < prediction.mean_ln);
            assert!(prediction.mean_ln < prediction.p90_ln);
        }
    }

    #[test]
    fn gbm_round_trips_through_json() {
        let rows = gbm_rows(50);
        let mut gbm = FittedRegressor::new(Method::Gbm);
        gbm.fit(&rows, FeatureLayout::new(0)).expect("fit");
        let input = ModelInput {
            embeddings: vec![0.5],
            features: vec![0.5, 1.5],
        };
        let before = gbm.predict(&input).expect("predict");

        let json = serde_json::to_vec(&gbm).expect("serialize");
        let restored: FittedRegressor = serde_json::from_slice(&json).expect("deserialize");
        let after = restored.predict(&input).expect("predict");
        assert_eq!(before, after);
    }

    #[test]
    fn gbm_validates_its_inputs() {
        let mut gbm = FittedRegressor::new(Method::Gbm);
        assert!(gbm.fit(&[], FeatureLayout::new(0)).is_err());
        let mut empty = gbm_rows(40);
        empty[3].input.features.clear();
        assert!(gbm.fit(&empty, FeatureLayout::new(0)).is_err());
        let mut without = gbm_rows(40);
        for row in &mut without {
            row.input.features.clear();
        }
        assert!(gbm.fit(&without, FeatureLayout::new(0)).is_err());

        let fitted = {
            let mut model = FittedRegressor::new(Method::Gbm);
            model
                .fit(&gbm_rows(40), FeatureLayout::new(0))
                .expect("fit");
            model
        };
        assert!(
            fitted
                .predict(&ModelInput {
                    embeddings: vec![0.5],
                    features: Vec::new(),
                })
                .is_err()
        );
    }

    #[test]
    fn fitted_regressor_dispatches_to_its_method() {
        let rows: Vec<TrainingRow> = (0..45)
            .map(|i| {
                let (size_hint, hours) = if i % 2 == 0 {
                    (SizeHint::M, 1.0f64)
                } else {
                    (SizeHint::L, 10.0f64)
                };
                TrainingRow {
                    input: ModelInput {
                        embeddings: vec![1.0, 0.0],
                        features: numeric(size_hint).features().expect("features"),
                    },
                    y: hours.ln(),
                }
            })
            .collect();
        for method in Method::ALL {
            let mut regressor = FittedRegressor::new(method);
            assert_eq!(regressor.method(), method);
            regressor.fit(&rows, layout()).expect("fit");
            let prediction = regressor
                .predict(&ModelInput {
                    embeddings: vec![1.0, 0.0],
                    features: numeric(SizeHint::M).features().expect("features"),
                })
                .expect("predict");
            assert!(prediction.mean_ln.is_finite());
            assert!(prediction.p10_ln <= prediction.p90_ln);
            assert!(prediction.mean_hours() > 0.1 && prediction.mean_hours() < 50.0);
        }
    }
}
