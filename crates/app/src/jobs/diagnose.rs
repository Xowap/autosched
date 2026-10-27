//! Turning a known failure into something the user can act on
//! (`docs/spec/12-application.md` §4).
//!
//! The libraries keep their typed error chains and the jobs add context naming
//! the operation; this is the last step: recognise the handful of failures
//! that have a fix and say it. A failure nobody recognises gets no hint — the
//! one-line message and the error chain in Activity are what the user sees,
//! never raw debug output.
//!
//! Matching is on the rendered chain (every `source()` level, lowercased),
//! because that is what a call carries: the typed errors of `autosched-linear`,
//! `autosched-estimate`, `autosched-replicate` and the `ssh` exit status all
//! end up as text here, and a new error type can only ever *stop* matching —
//! it can never make a hint wrong.

/// A thing to try, shown under a failure in a notification and in Activity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hint {
    message: String,
}

impl Hint {
    /// The sentence the UI shows.
    pub fn message(&self) -> &str {
        &self.message
    }
}

/// One recognised failure.
struct Rule {
    /// Substrings of the chain that identify it; **all** must be present.
    needles: &'static [&'static str],
    /// What to do about it.
    hint: &'static str,
}

/// The failures of spec 12 §4, in matching order (the most specific first).
const RULES: &[Rule] = &[
    Rule {
        needles: &["401"],
        hint: "Linear refused the API key: check it in Settings › Linear.",
    },
    Rule {
        needles: &["unauthorized"],
        hint: "Linear refused the API key: check it in Settings › Linear.",
    },
    Rule {
        needles: &["invalid api key"],
        hint: "The API key was refused: check it in Settings.",
    },
    Rule {
        needles: &["no api key"],
        hint: "No API key is stored: add it in Settings.",
    },
    Rule {
        needles: &["keyring"],
        hint: "The OS keyring is not reachable: see the notice in Settings and start a Secret Service.",
    },
    Rule {
        needles: &["429"],
        hint: "Rate limited by Linear: Autosched backs off (1 s, 2 s, 4 s … up to 60 s) and retries on its next run.",
    },
    Rule {
        needles: &["ratelimited"],
        hint: "Rate limited by Linear: Autosched backs off (1 s, 2 s, 4 s … up to 60 s) and retries on its next run.",
    },
    Rule {
        needles: &["s3", "403"],
        hint: "The bucket refused the credentials: check the access key and secret in Settings › Backup.",
    },
    Rule {
        needles: &["403", "credential"],
        hint: "The bucket refused the credentials: check the access key and secret in Settings › Backup.",
    },
    Rule {
        needles: &["no such bucket"],
        hint: "The bucket does not exist: check its name in Settings › Backup.",
    },
    Rule {
        needles: &["database is locked"],
        hint: "The database is busy: another Autosched is writing to it, or a write is still in flight.",
    },
    Rule {
        needles: &["database disk image is malformed"],
        hint: "The database file is corrupt: restore a generation in Settings › Backup.",
    },
    Rule {
        needles: &["exit status 255"],
        hint: "The machine could not be reached over ssh: check the ssh destination in Settings › Work reports.",
    },
    Rule {
        needles: &["connection refused"],
        hint: "Nothing answered at that address: check the endpoint in Settings.",
    },
];

/// The hint for `error`, when this failure is one we know.
///
/// `error` is rendered with every `source()` level, which is also what the
/// Activity page shows as the error chain (spec 12 §3).
pub fn diagnose(error: &anyhow::Error) -> Option<Hint> {
    let chain = crate::jobs::error_chain(error).to_lowercase();
    RULES.iter().find_map(|rule| {
        rule.needles
            .iter()
            .all(|needle| chain.contains(needle))
            .then(|| Hint {
                message: rule.hint.to_owned(),
            })
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_missing_or_refused_key_points_at_the_settings() {
        let error = anyhow::anyhow!("Linear API returned HTTP 401 Unauthorized")
            .context("Linear sync: fetch page 2 of mine issues");
        let hint = diagnose(&error).expect("a hint");
        assert!(hint.message().contains("Settings › Linear"));
    }

    #[test]
    fn a_rate_limit_says_what_happens_next() {
        let error = anyhow::anyhow!("Linear API returned HTTP 429 after 6 attempts");
        assert!(diagnose(&error).unwrap().message().contains("backs off"));
    }

    #[test]
    fn an_ssh_failure_names_the_destination_settings() {
        let error =
            anyhow::anyhow!("ssh: exit status 255").context("ingest the work reports of laptop");
        assert!(diagnose(&error).unwrap().message().contains("Work reports"));
    }

    #[test]
    fn a_refused_bucket_names_the_backup_settings() {
        let error = anyhow::anyhow!("S3 error: 403 Forbidden").context("listing prefix");
        assert!(diagnose(&error).unwrap().message().contains("Backup"));
    }

    #[test]
    fn a_cause_deep_in_the_chain_still_matches() {
        // The contexts are the operation names; the cause at the bottom of the
        // chain carries the status.
        let error = anyhow::anyhow!("HTTP 429 Too Many Requests")
            .context("fetch page 2 of mine issues")
            .context("Linear sync of work");
        let hint = diagnose(&error).expect("a hint");
        assert!(hint.message().contains("Rate limited"));
    }

    #[test]
    fn a_keyring_that_cannot_be_read_says_so() {
        let error = anyhow::anyhow!(
            "reading the secret openrouter/api_key: the OS keyring is not available"
        );
        assert!(diagnose(&error).unwrap().message().contains("keyring"));
    }

    #[test]
    fn an_unrecognised_failure_gets_no_hint() {
        let error = anyhow::anyhow!("the reply was not JSON");
        assert_eq!(diagnose(&error), None);
    }
}
