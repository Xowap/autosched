//! Features of spec 06 §4: one PCA per text aspect (fit with an SVD from
//! `nalgebra`, no BLAS) plus the numeric block.

use nalgebra::DMatrix;
use serde::{Deserialize, Serialize};

use crate::aspects::{SizeHint, TEXT_ASPECTS, Uncertainty};
use crate::error::{Error, Result};

/// The five normalized aspect embeddings of one issue, in [`TEXT_ASPECTS`]
/// order.
pub type AspectEmbeddings = [Vec<f32>; TEXT_ASPECTS.len()];

/// PCA of one text aspect, fitted on the training embeddings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pca {
    /// Dimension of the vectors this PCA was fitted on.
    dim: usize,
    /// The mean of the training rows (subtracted before projecting).
    mean: Vec<f64>,
    /// The components, one `dim`-long vector each, most significant first.
    components: Vec<Vec<f64>>,
}

impl Pca {
    /// Most components one aspect contributes (spec 06 §4).
    pub const MAX_COMPONENTS: usize = 8;

    /// `k = min(8, n − 1)` components for `n` training rows (spec 06 §4).
    pub fn components_for(rows: usize) -> usize {
        rows.saturating_sub(1).min(Self::MAX_COMPONENTS)
    }

    /// Fit on `rows` (the training embeddings of one aspect).
    ///
    /// The number of components is [`Self::components_for`], capped by the
    /// dimension of the vectors themselves (a projection cannot have more
    /// directions than the space it projects from): with fewer than two
    /// training rows there is no direction to learn and the aspect
    /// contributes nothing, which is what the `prior` model of spec 06 §5
    /// needs (`n < 10`).
    pub fn fit(rows: &[Vec<f32>]) -> Result<Self> {
        let dim = match rows.first() {
            Some(first) => first.len(),
            None => 0,
        };
        if let Some(bad) = rows.iter().find(|row| row.len() != dim) {
            return Err(Error::Model(format!(
                "PCA rows have different dimensions: {dim} and {}",
                bad.len()
            )));
        }
        if dim == 0 {
            return Ok(Self {
                dim,
                mean: Vec::new(),
                components: Vec::new(),
            });
        }

        let n = rows.len();
        let mut mean = vec![0.0f64; dim];
        for row in rows {
            for (slot, value) in mean.iter_mut().zip(row) {
                *slot += f64::from(*value);
            }
        }
        for slot in &mut mean {
            *slot /= n as f64;
        }

        let components = Self::components_for(n).min(dim);
        if components == 0 {
            return Ok(Self {
                dim,
                mean,
                components: Vec::new(),
            });
        }

        let mut flat = Vec::with_capacity(n * dim);
        for row in rows {
            for (value, centre) in row.iter().zip(&mean) {
                flat.push(f64::from(*value) - centre);
            }
        }
        let matrix = DMatrix::from_row_slice(n, dim, &flat);
        // Thin SVD: `v_t` is `min(n, dim) × dim`, already sorted by
        // descending singular value.
        let svd = matrix.svd(false, true);
        let v_t = svd
            .v_t
            .ok_or_else(|| Error::Model("SVD returned no right singular vectors".to_owned()))?;
        if v_t.nrows() < components {
            return Err(Error::Model(format!(
                "SVD returned {} components, {components} expected",
                v_t.nrows()
            )));
        }

        let mut selected = Vec::with_capacity(components);
        for row in 0..components {
            let component: Vec<f64> = (0..dim).map(|column| v_t[(row, column)]).collect();
            selected.push(fix_sign(component));
        }
        Ok(Self {
            dim,
            mean,
            components: selected,
        })
    }

    /// How many dimensions one aspect contributes.
    pub fn components(&self) -> usize {
        self.components.len()
    }

    /// The dimension of the vectors this PCA was fitted on.
    pub fn dim(&self) -> usize {
        self.dim
    }

    /// Project `vector` onto the components.
    pub fn transform(&self, vector: &[f32]) -> Result<Vec<f64>> {
        if self.components.is_empty() {
            return Ok(Vec::new());
        }
        if vector.len() != self.dim {
            return Err(Error::Model(format!(
                "PCA of dimension {} cannot project a vector of {} values",
                self.dim,
                vector.len()
            )));
        }
        Ok(self
            .components
            .iter()
            .map(|component| {
                component
                    .iter()
                    .zip(vector)
                    .zip(&self.mean)
                    .map(|((weight, value), centre)| weight * (f64::from(*value) - centre))
                    .sum()
            })
            .collect())
    }
}

/// Flip a component so its largest entry is positive: `SVD` signs are
/// arbitrary, and the artefact must be reproducible.
fn fix_sign(mut component: Vec<f64>) -> Vec<f64> {
    let mut largest = 0usize;
    for (index, value) in component.iter().enumerate() {
        if value.abs() > component[largest].abs() {
            largest = index;
        }
    }
    if component.get(largest).is_some_and(|value| *value < 0.0) {
        for value in &mut component {
            *value = -*value;
        }
    }
    component
}

/// The numeric features of spec 06 §4, and the offsets of the ones the models
/// read back out of a feature vector.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeatureLayout {
    /// PCA components per text aspect.
    pub components_per_aspect: usize,
}

impl FeatureLayout {
    /// One slot per Linear priority (`0 none … 4 low`).
    pub const PRIORITY_COUNT: usize = 5;

    /// `ln(1 + description chars)`, children, priority one-hot, Linear
    /// estimate, its missing flag, size hint, uncertainty, has due date,
    /// label count.
    pub const NUMERIC_DIMS: usize = 1 + 1 + Self::PRIORITY_COUNT + 2 + 1 + 1 + 1 + 1;

    /// A layout of `components_per_aspect` components per aspect.
    pub fn new(components_per_aspect: usize) -> Self {
        Self {
            components_per_aspect,
        }
    }

    /// Dimensions the PCA block contributes (5 × k).
    pub fn aspect_dims(&self) -> usize {
        self.components_per_aspect * TEXT_ASPECTS.len()
    }

    /// Length of a feature vector built with this layout.
    pub fn dims(&self) -> usize {
        self.aspect_dims() + Self::NUMERIC_DIMS
    }

    /// Index of the `size_hint` ordinal, when the vector has this layout.
    pub fn size_hint_index(&self) -> Option<usize> {
        let index = self.aspect_dims() + 1 + 1 + Self::PRIORITY_COUNT + 2;
        Some(index)
    }

    /// The `size_hint` stored in a feature vector, or `None` when the vector
    /// does not have this layout.
    pub fn size_hint(&self, features: &[f64]) -> Option<SizeHint> {
        if features.len() != self.dims() {
            return None;
        }
        let ordinal = features[self.size_hint_index()?];
        if !(0.0..=4.0).contains(&ordinal) {
            return None;
        }
        SizeHint::from_ordinal(ordinal.round() as usize)
    }

    /// Build the feature vector of one issue: the PCA projections of its five
    /// aspects, then the numeric block.
    pub fn features(
        &self,
        pca: &[Pca; TEXT_ASPECTS.len()],
        embeddings: &AspectEmbeddings,
        numeric: &NumericInput,
    ) -> Result<Vec<f64>> {
        let mut features = Vec::with_capacity(self.dims());
        for (projector, embedding) in pca.iter().zip(embeddings) {
            if projector.components() != self.components_per_aspect {
                return Err(Error::Model(format!(
                    "the model has {} components per aspect, the layout {}",
                    projector.components(),
                    self.components_per_aspect
                )));
            }
            features.extend(projector.transform(embedding)?);
        }
        features.extend(numeric.features()?);
        Ok(features)
    }
}

/// The numeric part of spec 06 §4.
#[derive(Clone, Debug, PartialEq)]
pub struct NumericInput {
    /// Characters of the issue description.
    pub description_chars: usize,
    /// Number of sub-issues.
    pub children: usize,
    /// Linear priority (`0 none … 4 low`).
    pub priority: u8,
    /// Points declared in Linear.
    pub linear_estimate: Option<f64>,
    /// The `size_hint` aspect.
    pub size_hint: SizeHint,
    /// The `uncertainty` aspect.
    pub uncertainty: Uncertainty,
    /// Whether the issue has a due date.
    pub has_due_date: bool,
    /// Number of labels.
    pub label_count: usize,
}

impl NumericInput {
    /// The numeric block, in [`FeatureLayout`] order.
    pub fn features(&self) -> Result<Vec<f64>> {
        let priority = usize::from(self.priority);
        if priority >= FeatureLayout::PRIORITY_COUNT {
            return Err(Error::Model(format!(
                "priority {} is outside 0..{}",
                self.priority,
                FeatureLayout::PRIORITY_COUNT - 1
            )));
        }
        let mut features = Vec::with_capacity(FeatureLayout::NUMERIC_DIMS);
        features.push(((1 + self.description_chars) as f64).ln());
        features.push(self.children as f64);
        for slot in 0..FeatureLayout::PRIORITY_COUNT {
            features.push(if slot == priority { 1.0 } else { 0.0 });
        }
        features.push(self.linear_estimate.unwrap_or(0.0));
        features.push(if self.linear_estimate.is_some() {
            1.0
        } else {
            0.0
        });
        features.push(self.size_hint.ordinal() as f64);
        features.push(self.uncertainty.ordinal() as f64);
        features.push(if self.has_due_date { 1.0 } else { 0.0 });
        features.push(self.label_count as f64);
        Ok(features)
    }
}

/// Everything a regressor sees about one issue.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelInput {
    /// The concatenation of the five normalized aspect embeddings: the space
    /// the kNN measures cosine similarity in (spec 06 §5).
    pub embeddings: Vec<f32>,
    /// PCA projections followed by the numeric block (spec 06 §4), the space
    /// the tree models are trained in.
    pub features: Vec<f64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numeric() -> NumericInput {
        NumericInput {
            description_chars: 100,
            children: 2,
            priority: 1,
            linear_estimate: Some(3.0),
            size_hint: SizeHint::L,
            uncertainty: Uncertainty::High,
            has_due_date: true,
            label_count: 2,
        }
    }

    #[test]
    fn numeric_block_follows_the_spec() {
        let features = numeric().features().expect("features");
        assert_eq!(features.len(), FeatureLayout::NUMERIC_DIMS);
        assert_eq!(features.len(), 13);
        assert!((features[0] - (101f64).ln()).abs() < 1e-12);
        assert_eq!(features[1], 2.0, "children");
        assert_eq!(&features[2..7], &[0.0, 1.0, 0.0, 0.0, 0.0], "priority");
        assert_eq!(features[7], 3.0, "linear estimate");
        assert_eq!(features[8], 1.0, "estimate present");
        assert_eq!(features[9], 3.0, "L");
        assert_eq!(features[10], 2.0, "high");
        assert_eq!(features[11], 1.0, "due date");
        assert_eq!(features[12], 2.0, "labels");

        let mut missing = numeric();
        missing.linear_estimate = None;
        let features = missing.features().expect("features");
        assert_eq!(features[7], 0.0);
        assert_eq!(features[8], 0.0);

        let mut bad = numeric();
        bad.priority = 5;
        assert!(bad.features().is_err(), "priority is validated");
    }

    #[test]
    fn layout_offsets_match_the_numeric_block() {
        for components in [0usize, 3, 8] {
            let layout = FeatureLayout::new(components);
            assert_eq!(layout.aspect_dims(), components * 5);
            assert_eq!(layout.dims(), components * 5 + 13);
            let index = layout.size_hint_index().expect("index");
            let mut features = vec![0.0; layout.dims()];
            features[index] = 4.0;
            assert_eq!(layout.size_hint(&features), Some(SizeHint::Xl));
            assert_eq!(layout.size_hint(&features[1..]), None, "wrong length");
            features[index] = 9.0;
            assert_eq!(layout.size_hint(&features), None, "not an ordinal");
        }
    }

    #[test]
    fn pca_recovers_the_main_direction() {
        // Two-dimensional points spread along (3, 4) / 5, centred on zero.
        let rows: Vec<Vec<f32>> = (0..10)
            .map(|i| {
                let t = i as f32 - 4.5;
                vec![3.0 * t, 4.0 * t]
            })
            .collect();
        let pca = Pca::fit(&rows).expect("fit");
        assert_eq!(pca.components(), 2, "min(8, n - 1) capped by the dimension");
        let first = pca.transform(&[3.0, 4.0]).expect("transform");
        assert!(
            (first[0].abs() - 5.0).abs() < 1e-4,
            "the first component is the direction itself: {first:?}"
        );
        assert!(
            first[1].abs() < 1e-4,
            "the second component carries no variance"
        );
        assert_eq!(pca.dim(), 2);
    }

    #[test]
    fn pca_centres_before_projecting() {
        let rows: Vec<Vec<f32>> = vec![
            vec![10.0, 0.0],
            vec![11.0, 0.0],
            vec![12.0, 0.0],
            vec![13.0, 0.0],
        ];
        let pca = Pca::fit(&rows).expect("fit");
        let projected = pca.transform(&[11.5, 0.0]).expect("transform");
        assert!(
            projected[0].abs() < 1e-6,
            "the training mean projects to zero: {projected:?}"
        );
    }

    #[test]
    fn pca_is_reproducible() {
        let rows: Vec<Vec<f32>> = (0..20)
            .map(|i| vec![(i % 3) as f32, (i % 5) as f32, (i % 7) as f32])
            .collect();
        let first = Pca::fit(&rows).expect("fit");
        let second = Pca::fit(&rows).expect("fit");
        assert_eq!(first, second);
        assert_eq!(
            first.components(),
            3,
            "min(8, n - 1) capped by the dimension"
        );
        assert_eq!(Pca::components_for(20), 8);
    }

    #[test]
    fn pca_needs_at_least_two_rows() {
        assert_eq!(Pca::components_for(0), 0);
        assert_eq!(Pca::components_for(1), 0);
        assert_eq!(Pca::components_for(2), 1);
        assert_eq!(Pca::components_for(9), 8);
        assert_eq!(Pca::components_for(40), 8);

        let empty = Pca::fit(&[]).expect("fit");
        assert_eq!(empty.components(), 0);
        assert_eq!(empty.transform(&[1.0, 2.0]).expect("transform").len(), 0);

        let one = Pca::fit(&[vec![1.0, 2.0]]).expect("fit");
        assert_eq!(one.components(), 0);
        assert_eq!(one.dim(), 2);
    }

    #[test]
    fn pca_rejects_mismatched_dimensions() {
        assert!(
            Pca::fit(&[vec![1.0, 2.0], vec![1.0]]).is_err(),
            "fit validates the row lengths"
        );
        let rows: Vec<Vec<f32>> = vec![vec![1.0, 0.0], vec![0.0, 1.0], vec![2.0, 2.0]];
        let pca = Pca::fit(&rows).expect("fit");
        assert!(pca.transform(&[1.0, 2.0, 3.0]).is_err());
    }

    #[test]
    fn feature_layout_joins_pca_and_numeric() {
        let rows: Vec<Vec<f32>> = vec![
            vec![1.0, 0.0, 2.0],
            vec![0.0, 1.0, 1.0],
            vec![1.0, 1.0, 0.0],
            vec![2.0, 0.0, 0.0],
        ];
        let pca = Pca::fit(&rows).expect("fit");
        let layout = FeatureLayout::new(pca.components());
        let embeddings: AspectEmbeddings = std::array::from_fn(|_| vec![1.0, 0.0, 2.0]);
        let aspects: [Pca; TEXT_ASPECTS.len()] = std::array::from_fn(|_| pca.clone());
        let features = layout
            .features(&aspects, &embeddings, &numeric())
            .expect("features");
        assert_eq!(features.len(), layout.dims());
        assert_eq!(layout.dims(), 3 * 5 + 13);
        assert_eq!(
            layout.size_hint(&features),
            Some(SizeHint::L),
            "the numeric block ends the vector"
        );

        let mismatched = FeatureLayout::new(2);
        assert!(
            mismatched
                .features(&aspects, &embeddings, &numeric())
                .is_err(),
            "layout and PCA must agree"
        );
    }
}
