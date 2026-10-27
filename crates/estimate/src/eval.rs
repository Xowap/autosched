//! Cross-validation and model selection (`docs/spec/06-estimation.md` §5).

use sea_orm::DatabaseConnection;
use serde::{Deserialize, Serialize};

use crate::dataset::{
    IssueFeatures, TrainingExample, complete_issues, training_examples, worked_hours_split,
};
use crate::error::Result;
use crate::features::FeatureLayout;
use crate::model::{fit_pca, input_of, training_rows};
use crate::regressor::{FittedRegressor, Method, Regressor};

/// Folds of the cross-validation (spec 06 §5).
pub const FOLDS: usize = 5;

/// MAE difference below which two methods count as tied (spec 06 §5).
const TIE: f64 = 1e-9;

/// The cross-validated error of one method (spec 06 §5).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MethodMetrics {
    /// Which method.
    pub method: Method,
    /// Mean absolute error of `ln(hours)`, out of fold.
    pub mae_ln: f64,
    /// Median absolute percentage error on hours, out of fold.
    pub median_ape: f64,
}

/// What the cross-validation measured, and which method it favours: the body
/// of `metrics_json` (spec 06 §5).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvalReport {
    /// Number of training examples.
    pub n: usize,
    /// Folds used.
    pub folds: usize,
    /// The eligible methods, simplest first.
    pub methods: Vec<MethodMetrics>,
    /// The method with the lowest out-of-fold MAE, ties going to the simpler
    /// one.
    pub selected: Method,
}

impl EvalReport {
    /// An empty report: nothing to cross-validate yet.
    pub fn empty() -> Self {
        Self {
            n: 0,
            folds: FOLDS,
            methods: Vec::new(),
            selected: Method::Prior,
        }
    }

    /// The metrics of one method.
    pub fn metrics(&self, method: Method) -> Option<&MethodMetrics> {
        self.methods.iter().find(|metrics| metrics.method == method)
    }
}

/// The methods eligible with `n` training examples (spec 06 §5).
pub fn eligible_methods(n: usize) -> Vec<Method> {
    Method::ALL
        .into_iter()
        .filter(|method| n >= method.min_samples())
        .collect()
}

/// Fold index of the `index`-th example: a deterministic split, so two calls
/// on the same data measure the same thing.
fn fold_of(index: usize, folds: usize) -> usize {
    index % folds
}

/// Cross-validate every eligible method and pick the best (spec 06 §5).
///
/// The PCA of a fold is fitted on that fold's training part only, so the
/// measurement is not contaminated by the examples it is scored on; the same
/// fold then measures every eligible method, which is what makes the
/// per-method comparison fair.
pub fn cross_validate(examples: &[TrainingExample], folds: usize) -> Result<EvalReport> {
    let n = examples.len();
    let methods = eligible_methods(n);
    if n < 2 {
        return Ok(EvalReport {
            n,
            folds,
            methods: Vec::new(),
            selected: Method::Prior,
        });
    }
    let fold_count = folds.min(n).max(1);

    let mut errors: Vec<Vec<(f64, f64)>> = vec![Vec::new(); methods.len()];
    for fold in 0..fold_count {
        let held_out: Vec<usize> = (0..n)
            .filter(|index| fold_of(*index, fold_count) == fold)
            .collect();
        let train: Vec<TrainingExample> = examples
            .iter()
            .enumerate()
            .filter(|(index, _)| fold_of(*index, fold_count) != fold)
            .map(|(_, example)| example.clone())
            .collect();
        if train.is_empty() || held_out.is_empty() {
            continue;
        }

        let issues: Vec<&IssueFeatures> = train.iter().map(|example| &example.issue).collect();
        let pca = fit_pca(&issues)?;
        let layout = FeatureLayout::new(pca[0].components());
        let rows = training_rows(&pca, layout, &train)?;

        for (slot, method) in methods.iter().enumerate() {
            let mut regressor = FittedRegressor::new(*method);
            regressor.fit(&rows, layout)?;
            for index in &held_out {
                let example = &examples[*index];
                let input = input_of(&pca, layout, &example.issue)?;
                errors[slot].push((example.y, regressor.predict(&input)?.mean_ln));
            }
        }
    }

    let mut metrics = Vec::with_capacity(methods.len());
    for (slot, method) in methods.iter().enumerate() {
        let errors = &errors[slot];
        if errors.is_empty() {
            continue;
        }
        let mae_ln = errors
            .iter()
            .map(|(y, y_hat)| (y - y_hat).abs())
            .sum::<f64>()
            / errors.len() as f64;
        let mut percentages: Vec<f64> = errors
            .iter()
            .map(|(y, y_hat)| ((y_hat - y).exp() - 1.0).abs())
            .collect();
        percentages.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        metrics.push(MethodMetrics {
            method: *method,
            mae_ln,
            median_ape: median(&percentages),
        });
    }

    let mut best: Option<&MethodMetrics> = None;
    for candidate in &metrics {
        match best {
            Some(current) if candidate.mae_ln < current.mae_ln - TIE => best = Some(candidate),
            Some(_) => {}
            None => best = Some(candidate),
        }
    }
    let selected = best.map_or(Method::Prior, |metrics| metrics.method);
    Ok(EvalReport {
        n,
        folds: fold_count,
        methods: metrics,
        selected,
    })
}

/// The median of a sorted sample.
fn median(sorted: &[f64]) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let middle = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[middle]
    } else {
        (sorted[middle - 1] + sorted[middle]) / 2.0
    }
}

/// Cross-validate the methods over the stored aspects and embeddings, for the
/// Settings › Estimation panel and the job summary (spec 06 §5, §6).
pub async fn eval(db: &DatabaseConnection, embedding_model: &str) -> Result<EvalReport> {
    let issues = complete_issues(db, embedding_model).await?;
    let hours = worked_hours_split(db).await?;
    let examples = training_examples(&issues, &hours);
    cross_validate(&examples, FOLDS)
}

/// The training examples currently in the database (spec 06 §3).
pub async fn training_set(
    db: &DatabaseConnection,
    embedding_model: &str,
) -> Result<Vec<TrainingExample>> {
    let issues = complete_issues(db, embedding_model).await?;
    let hours = worked_hours_split(db).await?;
    Ok(training_examples(&issues, &hours))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eligibility_follows_the_spec_thresholds() {
        assert_eq!(eligible_methods(0), vec![Method::Prior]);
        assert_eq!(eligible_methods(9), vec![Method::Prior]);
        assert_eq!(eligible_methods(10), vec![Method::Prior, Method::Knn]);
        assert_eq!(eligible_methods(39), vec![Method::Prior, Method::Knn]);
        assert_eq!(
            eligible_methods(40),
            vec![Method::Prior, Method::Knn, Method::Gbm]
        );
    }

    #[test]
    fn folds_are_deterministic_and_balanced() {
        let mut counts = [0usize; 5];
        for index in 0..10 {
            counts[fold_of(index, 5)] += 1;
        }
        assert_eq!(counts, [2, 2, 2, 2, 2]);
        assert_eq!(fold_of(7, 5), 2);
    }

    #[test]
    fn median_of_even_and_odd_samples() {
        assert_eq!(median(&[]), 0.0);
        assert_eq!(median(&[1.0]), 1.0);
        assert_eq!(median(&[1.0, 3.0]), 2.0);
        assert_eq!(median(&[1.0, 2.0, 6.0]), 2.0);
    }

    #[test]
    fn an_empty_training_set_selects_the_prior() {
        let report = cross_validate(&[], FOLDS).expect("cv");
        assert_eq!(report, EvalReport::empty());
        assert!(report.methods.is_empty());
    }
}
