//! phillydata: fetches regional economic data for the Philadelphia area and
//! writes a static site from it. It is a generator only; it serves nothing.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use jiff::Timestamp;

mod catalog;
mod derive;
mod fetch;
mod model;
mod pdftext;
mod site;
mod sources;
mod store;
mod validate;

use fetch::Fetcher;
use model::SourceData;
use sources::{FetchCx, RawDoc, Source};
use store::{State, Store};

/// Exit status when the site was built but at least one source is serving
/// older data than it should. Distinct from 1, which means nothing was built.
const EXIT_DEGRADED: u8 = 2;

#[derive(Parser)]
#[command(name = "phillydata", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Refresh every source that is due, then build the site.
    Run {
        #[command(flatten)]
        data: DataArgs,
        #[command(flatten)]
        site: SiteArgs,
        /// Refresh only these sources (comma-separated ids).
        #[arg(long, value_delimiter = ',')]
        only: Vec<String>,
        /// Refresh sources even if they are not due yet.
        #[arg(long)]
        force: bool,
        /// Make no network requests; build from the data already stored.
        #[arg(long)]
        offline: bool,
        /// User-Agent header sent with every request.
        #[arg(long, default_value = fetch::DEFAULT_USER_AGENT)]
        user_agent: String,
    },
    /// Fetch, check and store one source, without building the site.
    Fetch {
        source: String,
        /// Fetch everything the source has, as on a first run, instead of
        /// only what is new. Use after fixing a parser.
        #[arg(long)]
        full: bool,
        /// Like --full, and also accept the result when it has less history
        /// or fewer series than what is stored, which is otherwise refused
        /// as a sign of a cut-off download. Use when a parser fix is meant
        /// to remove something.
        #[arg(long)]
        replace: bool,
        #[command(flatten)]
        data: DataArgs,
        #[arg(long, default_value = fetch::DEFAULT_USER_AGENT)]
        user_agent: String,
    },
    /// Parse a saved raw document with a source's parser and print the result.
    Parse { source: String, file: PathBuf },
    /// Build the site from the data already stored.
    Build {
        #[command(flatten)]
        data: DataArgs,
        #[command(flatten)]
        site: SiteArgs,
    },
    /// Show when each source was last checked and what state it is in.
    Status {
        #[command(flatten)]
        data: DataArgs,
    },
}

#[derive(Args)]
struct DataArgs {
    /// Where downloads, last-good data and the run ledger are kept.
    #[arg(long, default_value = "var")]
    data_dir: PathBuf,
}

#[derive(Args)]
struct SiteArgs {
    /// Directory the finished site is written to. It is replaced as a whole.
    #[arg(long, default_value = "out/public")]
    out: PathBuf,
    /// The site's title.
    #[arg(long, default_value = catalog::DEFAULT_SITE_TITLE)]
    site_title: String,
}

fn main() -> ExitCode {
    match real_main() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// The exit status for a command line that could not be understood. The
/// argument parser's own choice for this is 2, which here already means
/// "built, but a source is behind": a mistyped option must not look like that
/// to the script that deploys the site.
const EXIT_USAGE: u8 = 64;

fn real_main() -> Result<ExitCode> {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            // Help and version are "errors" to the parser but not failures.
            let failed = e.use_stderr();
            e.print()?;
            return Ok(if failed {
                ExitCode::from(EXIT_USAGE)
            } else {
                ExitCode::SUCCESS
            });
        }
    };
    match cli.command {
        Command::Run {
            data,
            site,
            only,
            force,
            offline,
            user_agent,
        } => {
            let store = Store::open(&data.data_dir)?;
            let _lock = store.lock()?;
            let mut state = store.load_state()?;
            let mut fetcher = if offline {
                Fetcher::offline()
            } else {
                Fetcher::new(&user_agent, state.quotas.clone())
            };
            for id in &only {
                if sources::by_id(id).is_none() {
                    bail!("unknown source {id:?}; known sources: {}", known_ids());
                }
            }
            if !offline {
                for source in sources::all() {
                    if !only.is_empty() && !only.iter().any(|id| id == source.id()) {
                        continue;
                    }
                    let outcome = refresh(source.as_ref(), &store, &mut state, &mut fetcher, force);
                    println!("{:<12} {outcome}", source.id());
                    // Save after every source, so a later crash loses nothing,
                    // least of all the count of rationed requests already sent.
                    state.quotas = fetcher.ledger().clone();
                    store.save_state(&state)?;
                }
            }
            build_site(&store, &state, &site)
        }
        Command::Fetch {
            source,
            full,
            replace,
            data,
            user_agent,
        } => {
            let full = full || replace;
            let source = find_source(&source)?;
            let store = Store::open(&data.data_dir)?;
            let _lock = store.lock()?;
            let mut state = store.load_state()?;
            if full && let Some(entry) = state.sources.get_mut(source.id()) {
                // Forget what was seen before, so everything is fetched
                // again. The stored data stays until the new data passes.
                entry.marker = None;
                entry.last_full = None;
                entry.raw_sha256 = None;
            }
            let mut fetcher = Fetcher::new(&user_agent, state.quotas.clone());
            let outcome = refresh_with(source.as_ref(), &store, &mut state, &mut fetcher, true, replace);
            state.quotas = fetcher.ledger().clone();
            store.save_state(&state)?;
            println!("{:<12} {outcome}", source.id());
            Ok(if matches!(outcome, Outcome::Failed(_)) {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            })
        }
        Command::Parse { source, file } => {
            let source = find_source(&source)?;
            let bytes = std::fs::read(&file).with_context(|| format!("reading {}", file.display()))?;
            let name = file
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("document")
                .to_string();
            let series = source.parse(&[RawDoc {
                name,
                url: format!("file://{}", file.display()),
                bytes,
            }])?;
            println!("{}", serde_json::to_string_pretty(&series)?);
            Ok(ExitCode::SUCCESS)
        }
        Command::Build { data, site } => {
            let store = Store::open(&data.data_dir)?;
            let _lock = store.lock()?;
            let state = store.load_state()?;
            build_site(&store, &state, &site)
        }
        Command::Status { data } => {
            let store = Store::open(&data.data_dir)?;
            print_status(&store.load_state()?);
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn known_ids() -> String {
    sources::all().iter().map(|s| s.id()).collect::<Vec<_>>().join(", ")
}

fn find_source(id: &str) -> Result<Box<dyn Source>> {
    sources::by_id(id).with_context(|| format!("unknown source {id:?}; known sources: {}", known_ids()))
}

fn build_site(store: &Store, state: &State, args: &SiteArgs) -> Result<ExitCode> {
    let cfg = site::SiteConfig {
        title: args.site_title.clone(),
    };
    let report = site::build(store, state, &cfg, &args.out)?;
    println!(
        "built {} files into {} (content hash {})",
        report.files,
        args.out.display(),
        report.content_hash
    );
    for warning in &report.warnings {
        println!("warning: {warning}");
    }
    if report.degraded {
        println!("degraded: at least one source is serving older data; see status.json");
        return Ok(ExitCode::from(EXIT_DEGRADED));
    }
    Ok(ExitCode::SUCCESS)
}

enum Outcome {
    /// Checked recently enough; not asked again.
    NotDue,
    /// Fetched, and identical to what is already stored.
    Unchanged,
    Updated {
        series: usize,
        through: String,
        warnings: Vec<String>,
    },
    /// The previous data, if any, stays in place.
    Failed(String),
}

impl std::fmt::Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Outcome::NotDue => write!(f, "not due"),
            Outcome::Unchanged => write!(f, "unchanged"),
            Outcome::Updated {
                series,
                through,
                warnings,
            } => {
                write!(f, "updated: {series} series through {through}")?;
                for w in warnings {
                    write!(f, "\n             warning: {w}")?;
                }
                Ok(())
            }
            Outcome::Failed(why) => write!(f, "FAILED, keeping the last good data: {why}"),
        }
    }
}

/// Bring one source up to date. Never returns an error: a failure is
/// recorded in the ledger and the source's last good data is left alone.
fn refresh(source: &dyn Source, store: &Store, state: &mut State, fetcher: &mut Fetcher, force: bool) -> Outcome {
    refresh_with(source, store, state, fetcher, force, false)
}

/// As [`refresh`]. With `replace`, the new data is checked on its own and
/// not against what is stored, so it may have less history than before.
fn refresh_with(
    source: &dyn Source,
    store: &Store,
    state: &mut State,
    fetcher: &mut Fetcher,
    force: bool,
    replace: bool,
) -> Outcome {
    let now = now_utc();
    let entry = state.sources.entry(source.id().to_string()).or_default();
    let had_error = entry.last_error.is_some();
    if !force && !had_error && !is_due(entry.last_success.as_deref(), source.cadence().min_age_secs(), now) {
        return Outcome::NotDue;
    }
    entry.last_checked = Some(now.to_string());
    let last_full = entry.last_full.as_deref().and_then(|t| t.parse().ok());
    let refreshed = try_refresh(
        source,
        store,
        entry.raw_sha256.as_deref(),
        last_full,
        entry.marker.as_deref(),
        fetcher,
        now,
        replace,
    );
    match refreshed {
        Ok(Refreshed::NothingNew) => {
            entry.last_success = Some(now.to_string());
            entry.last_error = None;
            Outcome::Unchanged
        }
        Ok(Refreshed::Fetched {
            full,
            raw_sha256,
            marker,
            change,
        }) => {
            entry.last_success = Some(now.to_string());
            entry.last_error = None;
            if full {
                entry.last_full = Some(now.to_string());
            }
            if marker.is_some() {
                entry.marker = marker;
            }
            // The raw hash identifies a complete download. After a partial
            // one it no longer describes what is stored, so it is dropped.
            entry.raw_sha256 = full.then_some(raw_sha256);
            match change {
                Change::None => Outcome::Unchanged,
                Change::Updated { data, warnings } => {
                    let through = data.data_through().map(|p| p.to_string());
                    entry.last_changed = Some(now.to_string());
                    entry.data_through = through.clone();
                    Outcome::Updated {
                        series: data.series.len(),
                        through: through.unwrap_or_else(|| "n/a".into()),
                        warnings,
                    }
                }
            }
        }
        Err(e) => {
            let why = format!("{e:#}");
            entry.last_error = Some(why.clone());
            Outcome::Failed(why)
        }
    }
}

/// The current time to whole seconds; the ledger has no use for nanoseconds.
fn now_utc() -> Timestamp {
    let now = Timestamp::now();
    Timestamp::from_second(now.as_second()).unwrap_or(now)
}

fn is_due(last_success: Option<&str>, min_age_secs: i64, now: Timestamp) -> bool {
    let Some(last) = last_success.and_then(|t| t.parse::<Timestamp>().ok()) else {
        return true;
    };
    now.duration_since(last).as_secs() >= min_age_secs
}

enum Refreshed {
    /// The publisher has nothing new, so nothing was downloaded.
    NothingNew,
    Fetched {
        /// The fetch covered the source's whole history.
        full: bool,
        raw_sha256: String,
        marker: Option<String>,
        change: Change,
    },
}

enum Change {
    /// What was fetched says the same as what is stored.
    None,
    Updated {
        data: SourceData,
        warnings: Vec<String>,
    },
}

#[allow(clippy::too_many_arguments)]
fn try_refresh(
    source: &dyn Source,
    store: &Store,
    known_sha256: Option<&str>,
    last_full: Option<Timestamp>,
    marker: Option<&str>,
    fetcher: &mut Fetcher,
    now: Timestamp,
    replace: bool,
) -> Result<Refreshed> {
    let previous = store.load_norm(source.id())?;
    let fetched = source
        .fetch(&mut FetchCx {
            fetcher,
            previous: previous.as_ref(),
            last_full,
            marker,
            now,
        })
        .context("download")?;
    if fetched.unchanged {
        if previous.is_none() {
            bail!("the source reported nothing new, but nothing is stored yet");
        }
        return Ok(Refreshed::NothingNew);
    }
    let full = fetched.full;
    let raw_sha256 = hash_docs(&fetched.docs);
    let same = |marker: Option<String>| Refreshed::Fetched {
        full,
        raw_sha256: raw_sha256.clone(),
        marker,
        change: Change::None,
    };
    // Same bytes as last time: nothing to parse.
    if full && previous.is_some() && known_sha256 == Some(raw_sha256.as_str()) {
        return Ok(same(fetched.marker));
    }
    let parsed = source.parse(&fetched.docs).context("parse")?;
    let mut series = match (&previous, full) {
        (_, true) => parsed,
        (Some(prev), false) => sources::overlay(&prev.series, parsed),
        (None, false) => bail!("a partial fetch needs stored history to lay it over, and there is none"),
    };
    sources::fill_gaps(&mut series);
    source.finish(&mut series);
    // Different bytes can still say the same thing, for instance a response
    // that carries its own timing. Only a change in the series counts.
    if previous.as_ref().is_some_and(|prev| prev.series == series) {
        return Ok(same(fetched.marker));
    }
    let compare_with = previous.as_ref().filter(|_| !replace).map(|p| p.series.as_slice());
    let warnings = validate::check(&series, compare_with).context("validation")?;
    let fetched_at = now.to_string();
    for doc in &fetched.docs {
        store.save_raw(source.id(), &doc.name, &doc.url, &fetched_at, &doc.bytes)?;
    }
    let data = SourceData {
        source: source.id().to_string(),
        fetched_at,
        series,
    };
    store.save_norm(&data)?;
    Ok(Refreshed::Fetched {
        full,
        raw_sha256,
        marker: fetched.marker,
        change: Change::Updated { data, warnings },
    })
}

/// One hash over all of a source's documents, names included, so a change
/// in any of them counts as a change.
fn hash_docs(docs: &[RawDoc]) -> String {
    let mut listing = String::new();
    for doc in docs {
        listing.push_str(&doc.name);
        listing.push(' ');
        listing.push_str(&store::sha256_hex(&doc.bytes));
        listing.push('\n');
    }
    store::sha256_hex(listing.as_bytes())
}

fn print_status(state: &State) {
    for source in sources::all() {
        let Some(st) = state.sources.get(source.id()) else {
            println!("{:<12} never fetched", source.id());
            continue;
        };
        println!(
            "{:<12} through {:<8} checked {}  changed {}",
            source.id(),
            st.data_through.as_deref().unwrap_or("n/a"),
            st.last_checked.as_deref().unwrap_or("never"),
            st.last_changed.as_deref().unwrap_or("never"),
        );
        if let Some(err) = &st.last_error {
            println!("             last attempt failed: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    use crate::model::{Adjust, Freq, Geo, GeoKind, Observation, Period, Series, SourceRef};
    use crate::sources::{Cadence, Fetch};

    #[test]
    fn a_source_is_due_when_never_fetched_or_old_enough() {
        let now: Timestamp = "2026-12-09T18:00:00Z".parse().unwrap();
        let day = sources::Cadence::Daily.min_age_secs();
        assert!(is_due(None, day, now));
        assert!(is_due(Some("not a timestamp"), day, now));
        assert!(!is_due(Some("2026-12-09T06:00:00Z"), day, now));
        assert!(is_due(Some("2026-12-08T18:00:00Z"), day, now));
        let week = sources::Cadence::Weekly.min_age_secs();
        assert!(!is_due(Some("2026-12-04T18:00:00Z"), week, now));
        assert!(is_due(Some("2026-12-02T18:00:00Z"), week, now));
    }

    #[test]
    fn the_document_hash_depends_on_names_and_bytes() {
        let doc = |name: &str, bytes: &[u8]| RawDoc {
            name: name.into(),
            url: String::new(),
            bytes: bytes.to_vec(),
        };
        let a = hash_docs(&[doc("a.csv", b"1")]);
        assert_eq!(a, hash_docs(&[doc("a.csv", b"1")]));
        assert_ne!(a, hash_docs(&[doc("a.csv", b"2")]));
        assert_ne!(a, hash_docs(&[doc("b.csv", b"1")]));
    }

    #[test]
    fn command_line_is_well_formed() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    /// A source whose fetches are scripted: each call hands back the next
    /// entry, a document and whether it is the full history, or a failure.
    /// Documents are lines of `period,value`; `#` starts a comment.
    struct Fake {
        script: RefCell<VecDeque<std::result::Result<(&'static str, bool), &'static str>>>,
    }

    impl Fake {
        fn new(script: Vec<std::result::Result<(&'static str, bool), &'static str>>) -> Self {
            Fake {
                script: RefCell::new(script.into()),
            }
        }
    }

    impl Source for Fake {
        fn id(&self) -> &'static str {
            "fake"
        }
        fn label(&self) -> &'static str {
            "Fake"
        }
        fn publisher(&self) -> &'static str {
            "Nobody"
        }
        fn home_url(&self) -> &'static str {
            "https://example.org/"
        }
        fn terms(&self) -> &'static str {
            "None."
        }
        fn cadence(&self) -> Cadence {
            Cadence::Daily
        }
        fn fetch(&self, _cx: &mut FetchCx<'_>) -> Result<Fetch> {
            let next = self
                .script
                .borrow_mut()
                .pop_front()
                .expect("fetched more often than scripted");
            match next {
                Ok(("unchanged", _)) => Ok(Fetch::unchanged()),
                Ok((text, full)) => Ok(Fetch::of(
                    vec![RawDoc {
                        name: "fake.csv".into(),
                        url: "test://fake".into(),
                        bytes: text.as_bytes().to_vec(),
                    }],
                    full,
                )
                .with_marker(format!("marker for {} bytes", text.len()))),
                Err(why) => bail!(why),
            }
        }
        fn parse(&self, docs: &[RawDoc]) -> Result<Vec<Series>> {
            let text = std::str::from_utf8(&docs[0].bytes)?;
            let mut obs = Vec::new();
            for line in text.lines().filter(|l| !l.starts_with('#') && !l.is_empty()) {
                let (p, v) = line.split_once(',').with_context(|| format!("bad line {line:?}"))?;
                obs.push(Observation::new(p.parse::<Period>()?, v.parse()?));
            }
            Ok(vec![Series {
                id: "fake.x".into(),
                title: "Fake".into(),
                geo: Geo {
                    kind: GeoKind::Us,
                    code: "US".into(),
                    name: "United States".into(),
                },
                freq: Freq::Monthly,
                unit: "units".into(),
                adjust: Adjust::None,
                source: SourceRef {
                    name: "Fake".into(),
                    url: "https://example.org/".into(),
                    code: None,
                },
                notes: Vec::new(),
                obs,
            }])
        }
    }

    fn temp_store(tag: &str) -> (PathBuf, Store) {
        let dir = std::env::temp_dir().join(format!("phillydata-run-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(&dir).unwrap();
        (dir, store)
    }

    fn stored(store: &Store) -> Vec<(String, Option<f64>)> {
        let data = store.load_norm("fake").unwrap().expect("nothing stored");
        data.series[0].obs.iter().map(|o| (o.p.to_string(), o.v)).collect()
    }

    const JAN_FEB: &str = "2026-01,1\n2026-02,2\n";
    const JAN_MAR: &str = "2026-01,1\n2026-02,2\n2026-03,3\n";

    #[test]
    fn first_load_stores_the_data_and_an_identical_download_changes_nothing() {
        let (dir, store) = temp_store("first");
        let source = Fake::new(vec![Ok((JAN_FEB, true)), Ok((JAN_FEB, true))]);
        let mut state = State::default();
        let mut fetcher = Fetcher::offline();

        let outcome = refresh(&source, &store, &mut state, &mut fetcher, true);
        assert!(matches!(outcome, Outcome::Updated { series: 1, .. }), "{outcome}");
        let entry = &state.sources["fake"];
        assert_eq!(entry.data_through.as_deref(), Some("2026-02"));
        assert!(entry.last_full.is_some() && entry.raw_sha256.is_some() && entry.last_error.is_none());

        state.sources.get_mut("fake").unwrap().last_changed = Some("sentinel".into());
        let outcome = refresh(&source, &store, &mut state, &mut fetcher, true);
        assert!(matches!(outcome, Outcome::Unchanged), "{outcome}");
        assert_eq!(state.sources["fake"].last_changed.as_deref(), Some("sentinel"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_source_that_was_just_checked_is_not_asked_again() {
        let (dir, store) = temp_store("notdue");
        // One scripted fetch only: a second call would panic.
        let source = Fake::new(vec![Ok((JAN_FEB, true))]);
        let mut state = State::default();
        let mut fetcher = Fetcher::offline();
        refresh(&source, &store, &mut state, &mut fetcher, false);
        let outcome = refresh(&source, &store, &mut state, &mut fetcher, false);
        assert!(matches!(outcome, Outcome::NotDue), "{outcome}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_download_that_will_not_parse_leaves_the_last_good_data_in_place() {
        let (dir, store) = temp_store("badparse");
        let source = Fake::new(vec![
            Ok((JAN_FEB, true)),
            Ok(("<html>Access Denied</html>", true)),
            Ok((JAN_MAR, true)),
        ]);
        let mut state = State::default();
        let mut fetcher = Fetcher::offline();
        refresh(&source, &store, &mut state, &mut fetcher, true);
        let good = stored(&store);
        state.sources.get_mut("fake").unwrap().last_changed = Some("sentinel".into());

        let outcome = refresh(&source, &store, &mut state, &mut fetcher, true);
        assert!(
            matches!(&outcome, Outcome::Failed(why) if why.starts_with("parse")),
            "{outcome}"
        );
        assert_eq!(stored(&store), good, "stored data must be untouched");
        let entry = &state.sources["fake"];
        assert!(entry.last_error.is_some());
        assert_eq!(entry.last_changed.as_deref(), Some("sentinel"));

        // A failed source is retried on the next run even though it is not
        // otherwise due, and success clears the error.
        let outcome = refresh(&source, &store, &mut state, &mut fetcher, false);
        assert!(matches!(outcome, Outcome::Updated { .. }), "{outcome}");
        assert!(state.sources["fake"].last_error.is_none());
        assert_eq!(stored(&store).len(), 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_download_and_data_that_fails_validation_are_both_refused() {
        let (dir, store) = temp_store("refused");
        let source = Fake::new(vec![
            Ok((JAN_MAR, true)),
            Err("server answered HTTP 503"),
            // Shorter than what is stored: history must not shrink.
            Ok((JAN_FEB, true)),
        ]);
        let mut state = State::default();
        let mut fetcher = Fetcher::offline();
        refresh(&source, &store, &mut state, &mut fetcher, true);

        let outcome = refresh(&source, &store, &mut state, &mut fetcher, true);
        assert!(
            matches!(&outcome, Outcome::Failed(why) if why == "download: server answered HTTP 503"),
            "{outcome}"
        );
        let outcome = refresh(&source, &store, &mut state, &mut fetcher, true);
        assert!(
            matches!(&outcome, Outcome::Failed(why) if why.starts_with("validation")),
            "{outcome}"
        );
        assert_eq!(stored(&store).len(), 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_shorter_history_is_accepted_only_when_asked_for_by_name() {
        let (dir, store) = temp_store("replace");
        let source = Fake::new(vec![Ok((JAN_MAR, true)), Ok((JAN_FEB, true)), Ok((JAN_FEB, true))]);
        let mut state = State::default();
        let mut fetcher = Fetcher::offline();
        refresh(&source, &store, &mut state, &mut fetcher, true);
        assert_eq!(stored(&store).len(), 3);

        // An ordinary run refuses to lose a month.
        let outcome = refresh(&source, &store, &mut state, &mut fetcher, true);
        assert!(
            matches!(&outcome, Outcome::Failed(why) if why.contains("shrank")),
            "{outcome}"
        );
        assert_eq!(stored(&store).len(), 3);

        // The same download, with the operator saying the loss is meant.
        let outcome = refresh_with(&source, &store, &mut state, &mut fetcher, true, true);
        assert!(matches!(outcome, Outcome::Updated { .. }), "{outcome}");
        assert_eq!(stored(&store).len(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_recent_window_is_laid_over_stored_history() {
        let (dir, store) = temp_store("window");
        let source = Fake::new(vec![
            Ok((JAN_MAR, true)),
            // February revised, March repeated, April new; January not sent.
            Ok(("2026-02,2.5\n2026-03,3\n2026-04,4\n", false)),
        ]);
        let mut state = State::default();
        let mut fetcher = Fetcher::offline();
        refresh(&source, &store, &mut state, &mut fetcher, true);
        let full_at = state.sources["fake"].last_full.clone();
        state.sources.get_mut("fake").unwrap().last_full = Some("sentinel".into());

        let outcome = refresh(&source, &store, &mut state, &mut fetcher, true);
        assert!(matches!(outcome, Outcome::Updated { .. }), "{outcome}");
        assert_eq!(
            stored(&store),
            vec![
                ("2026-01".to_string(), Some(1.0)),
                ("2026-02".to_string(), Some(2.5)),
                ("2026-03".to_string(), Some(3.0)),
                ("2026-04".to_string(), Some(4.0)),
            ]
        );
        let entry = &state.sources["fake"];
        assert!(full_at.is_some());
        assert_eq!(
            entry.last_full.as_deref(),
            Some("sentinel"),
            "a window is not a full fetch"
        );
        assert!(
            entry.raw_sha256.is_none(),
            "a window's hash does not describe what is stored"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_source_with_nothing_new_keeps_its_data_and_its_marker() {
        let (dir, store) = temp_store("nothingnew");
        let source = Fake::new(vec![Ok((JAN_FEB, true)), Ok(("unchanged", false))]);
        let mut state = State::default();
        let mut fetcher = Fetcher::offline();
        refresh(&source, &store, &mut state, &mut fetcher, true);
        let marker = state.sources["fake"].marker.clone();
        assert_eq!(marker.as_deref(), Some("marker for 20 bytes"));
        let good = stored(&store);

        let outcome = refresh(&source, &store, &mut state, &mut fetcher, true);
        assert!(matches!(outcome, Outcome::Unchanged), "{outcome}");
        assert_eq!(stored(&store), good);
        assert_eq!(state.sources["fake"].marker, marker);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nothing_new_with_nothing_stored_is_a_failure_not_a_silent_blank() {
        let (dir, store) = temp_store("nothingatall");
        let source = Fake::new(vec![Ok(("unchanged", false))]);
        let mut state = State::default();
        let outcome = refresh(&source, &store, &mut state, &mut Fetcher::offline(), true);
        assert!(
            matches!(&outcome, Outcome::Failed(why) if why.contains("nothing is stored")),
            "{outcome}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn scattered_periods_fill_in_without_disturbing_the_rest() {
        let (dir, store) = temp_store("scattered");
        let source = Fake::new(vec![
            Ok((JAN_MAR, true)),
            // A revised January and a new May; nothing for April.
            Ok(("2026-01,1.5\n2026-05,5\n", false)),
        ]);
        let mut state = State::default();
        let mut fetcher = Fetcher::offline();
        refresh(&source, &store, &mut state, &mut fetcher, true);
        let outcome = refresh(&source, &store, &mut state, &mut fetcher, true);
        assert!(matches!(outcome, Outcome::Updated { .. }), "{outcome}");
        assert_eq!(
            stored(&store),
            vec![
                ("2026-01".to_string(), Some(1.5)),
                ("2026-02".to_string(), Some(2.0)),
                ("2026-03".to_string(), Some(3.0)),
                ("2026-04".to_string(), None),
                ("2026-05".to_string(), Some(5.0)),
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_window_with_nothing_stored_to_lay_it_over_is_refused() {
        let (dir, store) = temp_store("orphan");
        let source = Fake::new(vec![Ok((JAN_FEB, false))]);
        let mut state = State::default();
        let outcome = refresh(&source, &store, &mut state, &mut Fetcher::offline(), true);
        assert!(
            matches!(&outcome, Outcome::Failed(why) if why.contains("partial fetch")),
            "{outcome}"
        );
        assert!(store.load_norm("fake").unwrap().is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn different_bytes_that_say_the_same_thing_are_not_a_change() {
        let (dir, store) = temp_store("samedata");
        let source = Fake::new(vec![
            Ok((JAN_FEB, true)),
            Ok(("# served at another time\n2026-01,1\n2026-02,2\n", true)),
        ]);
        let mut state = State::default();
        let mut fetcher = Fetcher::offline();
        refresh(&source, &store, &mut state, &mut fetcher, true);
        let outcome = refresh(&source, &store, &mut state, &mut fetcher, true);
        assert!(matches!(outcome, Outcome::Unchanged), "{outcome}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
