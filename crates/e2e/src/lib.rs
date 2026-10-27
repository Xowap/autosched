//! The end-to-end harness of `docs/spec/10-e2e.md`.
//!
//! A scenario runs the **real pieces**: the real `autosched` binary on a
//! private Xvfb display with its own D-Bus session, AT-SPI bus and runtime
//! directory ([`session`]), a real SQLite file, the real client code. Only the
//! external SaaS APIs are faked, each by a local HTTP server the app is pointed
//! at through its normal settings ([`fake`]) — Linear GraphQL
//! ([`fake::linear`]), Everhour REST ([`fake::everhour`]) and OpenRouter
//! ([`fake::llm`]). S3 is a real API too: a local SeaweedFS container
//! ([`seaweed`]).
//!
//! A scenario is built from [`scenario::Scenario`]: it owns the artifact
//! directory (`target/e2e/<scenario>/`), a [`home::TempHome`], the temp
//! database, the test keyring file and the private [`session::Session`] the
//! real window runs on. Nothing here is a second implementation of the app: the
//! fixtures set state up the way a user would (settings and account rows, the
//! keyring file, work-report files) and read it back with SQL, and the UI is
//! driven through the accessibility tree of the real window
//! ([`ui::UiDriver`]).

pub mod app;
pub mod fake;
pub mod home;
pub mod opencode;
pub mod prereq;
pub mod scenario;
pub mod seaweed;
pub mod secrets;
pub mod session;
pub mod sshd;
pub mod ui;
