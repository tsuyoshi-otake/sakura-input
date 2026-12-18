//! The engine process.
//!
//! Windowless: it is started by a per-user logon task and lives until the
//! session ends (DESIGN 4.3), so a console subsystem binary would flash a
//! window at every logon. `--verbose` attaches to the console of whatever
//! started it, which is how it stays diagnosable when run by hand without
//! costing every user a black rectangle at logon.

#![cfg(windows)]
#![windows_subsystem = "windows"]

use sakura_engine::event_log::{prune_default_dumps, EngineEvent, EventLog, WidthScanStrategy};
use sakura_engine::fault_injection::Plan;
use sakura_engine::server::Server;
use std::time::Instant;

const TEST_PIPE_PREFIX: &str = r"\\.\pipe\SakuraInputEngineTest-";

/// Clean exit: a client asked the engine to stop.
const EXIT_OK: i32 = 0;
/// The engine could not start.
const EXIT_FAILED: i32 = 1;
/// Another engine already owns this session's pipe. Not an error — the
/// logon task and a manual launch can race, and the loser should be quiet
/// about it rather than leave a failure in the task scheduler's history.
const EXIT_ALREADY_RUNNING: i32 = 2;
/// This machine is below the instruction-set baseline the binary was built
/// for (DESIGN 3.2).
const EXIT_UNSUPPORTED_CPU: i32 = 3;

fn main() {
    if sakura_engine::long_conversion::CONTINUATION_PREVIEW
        && std::env::args_os()
            .skip(1)
            .eq(["--probe-continuation-preview"])
    {
        println!("continuation-preview-5");
        return;
    }
    let options = match startup_options(std::env::args().skip(1)) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("sakura-engine: {error}");
            std::process::exit(EXIT_FAILED);
        }
    };
    let started = Instant::now();
    let event_log = EventLog::open_default().ok();
    // First, so that startup itself, and every keystroke after it, runs at
    // the engine's own class rather than the logon task's below-normal one.
    record(
        event_log.as_ref(),
        EngineEvent::Priority {
            outcome: sakura_engine::process_priority::apply_engine_class(),
        },
    );
    match prune_default_dumps() {
        Ok(report) => record(
            event_log.as_ref(),
            EngineEvent::DumpsPruned {
                removed: report.removed,
                failures: report.failures,
            },
        ),
        Err(error) => record(
            event_log.as_ref(),
            EngineEvent::DumpPruneFailed {
                os_error: error.raw_os_error().unwrap_or(0),
            },
        ),
    }
    let verbose = options.verbose;
    if verbose {
        attach_parent_console();
    }

    // Arm the delays before the pipe exists, so no client can observe an
    // engine that is half-armed, and refuse to continue if arming fails:
    // a harness that believes it injected a stall, and did not, would read
    // "no input was lost" off a run that never tested anything.
    if let Some(plan) = options.fault_injection.as_ref() {
        if let Err(error) = sakura_engine::fault_injection::install(plan) {
            eprintln!("sakura-engine: {error}");
            std::process::exit(EXIT_FAILED);
        }
        if verbose {
            eprintln!("sakura-engine: fault injection: {}", plan.describe());
        }
    }

    // Before the pipe, before the dictionary, before anything can be waiting
    // on the answer: which vector kernel this machine gets, decided once
    // (DESIGN 3.2). Naming the concrete kernel in the log is what makes a later
    // "why is it slower here?" a question with an answer.
    match sakura_core::simd::startup() {
        Ok(kernel_set) => {
            let kernel = kernel_set.width_scan().metadata();
            record(
                event_log.as_ref(),
                EngineEvent::Startup {
                    width_scan: WidthScanStrategy::from_name(kernel.name),
                },
            );
            if verbose {
                eprintln!("sakura-engine: vector kernel: {}", kernel.name);
            }
        }
        Err(error) => {
            record(event_log.as_ref(), EngineEvent::UnsupportedCpu);
            // The installer refuses to install on such a machine, so
            // reaching this means the files were copied here by hand.
            if verbose {
                eprintln!("sakura-engine: {error}");
            }
            std::process::exit(EXIT_UNSUPPORTED_CPU);
        }
    }

    std::process::exit(
        match run(
            verbose,
            started,
            event_log.as_ref(),
            options.test_pipe.as_deref(),
            options.trace_write_delay_ms,
        ) {
            Ok(()) => {
                record(event_log.as_ref(), EngineEvent::Stopped);
                EXIT_OK
            }
            Err(error) if is_name_taken(&error) => {
                record(event_log.as_ref(), EngineEvent::AlreadyRunning);
                if verbose {
                    eprintln!("sakura-engine: another engine already has this session's pipe");
                }
                EXIT_ALREADY_RUNNING
            }
            Err(error) => {
                record(
                    event_log.as_ref(),
                    EngineEvent::StartupFailed {
                        hresult: error.code().0,
                    },
                );
                if verbose {
                    eprintln!("sakura-engine: {error}");
                }
                EXIT_FAILED
            }
        },
    );
}

fn run(
    verbose: bool,
    started: Instant,
    event_log: Option<&EventLog>,
    test_pipe: Option<&str>,
    trace_write_delay_ms: Option<u64>,
) -> windows::core::Result<()> {
    use std::sync::Arc;

    use windows::Win32::Foundation::E_FAIL;

    // AppContainer TSF clients authenticate the kernel-reported server PID
    // before sending Hello. Restricted tokens cannot use the ordinary
    // current-user ACE on process/token objects, so expose only the two
    // read-only identity queries they need. This must succeed before any pipe
    // is created; otherwise sandboxed hosts would connect and then fail closed
    // into pass-through input.
    sakura_ipc::security::allow_sandbox_identity_queries()?;

    let server = Server::new(verbose)?;
    let server = match test_pipe {
        Some(pipe_name) => server.with_explicit_test_pipe(pipe_name.to_owned()),
        None => server,
    };
    // Own the secured endpoint names before dictionary/store initialization.
    // A loser cannot mutate history/learning; failures drop the reservation.
    let server = server.reserve()?;

    // Own one bounded diagnostic writer before any request can enable tracing.
    // Failure disables this process's trace path rather than doing file I/O
    // synchronously on input. The TSF DLL never opts into this thread.
    let trace_writer = match start_trace_writer(trace_write_delay_ms) {
        Ok(writer) => Some(writer),
        Err(error) => {
            record(
                event_log,
                EngineEvent::DebugTraceUnavailable {
                    os_error: error.raw_os_error().unwrap_or(0),
                },
            );
            None
        }
    };

    let dictionary_path = sakura_engine::dictionary::default_path()
        .map_err(|error| windows::core::Error::new(E_FAIL, format!("dictionary path: {error}")))?;
    let conversion = sakura_engine::dictionary::open(&dictionary_path)
        .map_err(|error| windows::core::Error::new(E_FAIL, error.to_string()))?;
    let user_dictionary_path = sakura_engine::user_dictionary::default_path().ok();
    let user_dictionary_watcher = user_dictionary_path.as_ref().and_then(|path| {
        match sakura_engine::user_dictionary::UserDictionaryWatcher::start(
            path.clone(),
            Arc::clone(&conversion),
        ) {
            Ok(watcher) => {
                if verbose {
                    if let Some(error) = watcher.last_error() {
                        eprintln!(
                            "sakura-engine: user dictionary update rejected; keeping the last valid snapshot: {error}"
                        );
                    }
                }
                Some(watcher)
            }
            Err(error) => {
                if verbose {
                    eprintln!("sakura-engine: user dictionary watcher unavailable: {error}");
                }
                None
            }
        }
    });
    let learning = match sakura_engine::learning::default_path()
        .and_then(|path| sakura_engine::learning::LearningService::open(&path))
    {
        Ok(service) => Arc::new(service),
        Err(error) => {
            if verbose {
                eprintln!(
                    "sakura-engine: learning store unavailable; using volatile learning: {error}"
                );
            }
            Arc::new(sakura_engine::learning::LearningService::memory())
        }
    };
    let learning_path = learning.path();
    let learning_maintenance =
        match sakura_engine::learning::LearningMaintenance::start(Arc::clone(&learning)) {
            Ok(maintenance) => Some(maintenance),
            Err(error) => {
                if verbose {
                    eprintln!("sakura-engine: learning maintenance unavailable: {error}");
                }
                None
            }
        };
    let (preferences, profiles, config_path) = match sakura_engine::configuration::default_path() {
        Ok(path) => match sakura_engine::configuration::load(&path) {
            Ok(loaded) => (loaded.preferences, loaded.profiles, Some(path)),
            Err(error) => {
                if verbose {
                    eprintln!("sakura-engine: configuration unavailable; using defaults: {error}");
                }
                let preferences = sakura_core::Preferences::default();
                (
                    preferences,
                    sakura_core::default_app_profiles(preferences),
                    Some(path),
                )
            }
        },
        Err(error) => {
            if verbose {
                eprintln!("sakura-engine: configuration path unavailable; using defaults: {error}");
            }
            let preferences = sakura_core::Preferences::default();
            (
                preferences,
                sakura_core::default_app_profiles(preferences),
                None,
            )
        }
    };
    let prediction_requested =
        preferences.prediction_enabled || profiles.iter().any(|profile| profile.prediction_enabled);
    let profiles = Arc::<[sakura_core::AppProfile]>::from(profiles);
    let prediction_runtime = if prediction_requested {
        match sakura_engine::prediction::PredictionRuntime::start_with_learning(
            Arc::clone(&conversion),
            Arc::clone(&learning),
        ) {
            Ok(runtime) => Some(runtime),
            Err(error) => {
                if verbose {
                    eprintln!(
                        "sakura-engine: prediction worker unavailable; suggest disabled: {error}"
                    );
                }
                None
            }
        }
    } else {
        None
    };
    // `Off` is stronger than a no-op request gate: do not inspect the
    // deployment, allocate a coordination thread, or create a worker owner.
    // The child itself remains lazy for the two opt-in scopes.
    let long_conversion_runtime = if neural_reranker_requested(preferences.neural_reranker_scope) {
        match sakura_engine::long_conversion::LongConversionRuntime::discover(Arc::clone(
            &conversion,
        )) {
            Ok(runtime) => runtime,
            Err(error) => {
                if verbose {
                    eprintln!(
                        "sakura-engine: long-conversion reranker unavailable; using local ranking: {error}"
                    );
                }
                None
            }
        }
    } else {
        None
    };
    let server = server.with_startup_services(
        conversion,
        learning,
        prediction_runtime.as_ref().map(|runtime| runtime.service()),
        None,
        preferences,
        Arc::clone(&profiles),
    )?;
    let server = match long_conversion_runtime.as_ref() {
        Some(runtime) => server.with_long_conversion(runtime.service()),
        None => server,
    };
    let configuration_watcher = config_path.as_ref().and_then(|path| {
        match sakura_engine::configuration::ConfigurationWatcher::start(
            path.clone(),
            server.configuration_publisher(),
        ) {
            Ok(watcher) => Some(watcher),
            Err(error) => {
                if verbose {
                    eprintln!("sakura-engine: configuration watcher unavailable: {error}");
                }
                None
            }
        }
    });
    if verbose {
        eprintln!("sakura-engine: dictionary: {}", dictionary_path.display());
        if let Some(path) = learning_path {
            eprintln!("sakura-engine: learning: {}", path.display());
        }
        if let Some(path) = config_path {
            eprintln!("sakura-engine: configuration: {}", path.display());
        }
        if preferences.developer_mode {
            eprintln!("sakura-engine: developer input history: starting asynchronously");
        }
        if let Some(watcher) = user_dictionary_watcher.as_ref() {
            eprintln!(
                "sakura-engine: user dictionary: {}",
                watcher.path().display()
            );
        }
        eprintln!("sakura-engine: listening on {}", server.pipe_name());
    }
    let result = server.run_when_ready(|| {
        record(
            event_log,
            EngineEvent::Ready {
                elapsed_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
            },
        );
    });
    // The configuration watcher owns a polling thread and callbacks into the
    // dispatcher/UI state. Stop and join it before runtime services release.
    drop(configuration_watcher);
    drop(long_conversion_runtime);
    // The watcher owns a polling thread; dropping it here signals and joins
    // that thread before the engine process reaches its terminal state.
    drop(user_dictionary_watcher);
    if let Some(maintenance) = learning_maintenance {
        let _ = maintenance.stop();
    }
    if let Some(runtime) = prediction_runtime {
        let _ = runtime.stop();
    }
    if let Some(writer) = trace_writer {
        record(
            event_log,
            EngineEvent::DebugTraceStopped {
                stats: writer.stop(),
            },
        );
    }
    result
}

#[derive(Debug, Default, PartialEq, Eq)]
struct StartupOptions {
    verbose: bool,
    test_pipe: Option<String>,
    /// Present only for a harness that also asked for a private pipe. See
    /// `startup_options` for why the two arguments are tied together.
    fault_injection: Option<Plan>,
    trace_write_delay_ms: Option<u64>,
}

fn start_trace_writer(
    delay_ms: Option<u64>,
) -> std::io::Result<sakura_ipc::debug_trace::AsyncTraceWriter> {
    if let Some(delay_ms) = delay_ms {
        return sakura_ipc::debug_trace::start_async_writer_with_delay(
            std::time::Duration::from_millis(delay_ms),
        );
    }
    sakura_ipc::debug_trace::start_async_writer()
}

fn startup_options(arguments: impl IntoIterator<Item = String>) -> Result<StartupOptions, String> {
    let mut options = StartupOptions::default();
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--verbose" => options.verbose = true,
            "--test-pipe" => {
                let value = arguments
                    .next()
                    .ok_or_else(|| "--test-pipe requires a named-pipe path".to_owned())?;
                if options
                    .test_pipe
                    .replace(validate_test_pipe(value)?)
                    .is_some()
                {
                    return Err("--test-pipe may be supplied only once".to_owned());
                }
            }
            "--fault-injection" => {
                let value = arguments
                    .next()
                    .ok_or_else(|| "--fault-injection requires a delay plan".to_owned())?;
                if options
                    .fault_injection
                    .replace(Plan::parse(&value)?)
                    .is_some()
                {
                    return Err("--fault-injection may be supplied only once".to_owned());
                }
            }
            "--trace-write-delay-ms" => {
                if !sakura_ipc::debug_trace::WRITE_DELAY_FIXTURE_ENABLED {
                    return Err("--trace-write-delay-ms requires a dev-fixtures build".to_owned());
                }
                let value = arguments
                    .next()
                    .ok_or_else(|| "--trace-write-delay-ms requires milliseconds".to_owned())?;
                let delay: u64 = value
                    .parse()
                    .map_err(|_| "invalid trace delay".to_owned())?;
                if !(1..=10_000).contains(&delay)
                    || options.trace_write_delay_ms.replace(delay).is_some()
                {
                    return Err("trace delay must be supplied once in 1..10000 ms".to_owned());
                }
            }
            _ => {}
        }
    }
    // The delays exist so a stress harness can hold a real engine still at a
    // named moment; they have no purpose in front of a real user, and a
    // process that answers the session's production pipe is in front of one.
    // Tying the two arguments together here — rather than trusting the
    // caller — is what lets the shipped binary carry the injection points at
    // all: an engine bound to the production name refuses to start while the
    // argument is present, instead of starting and quietly stalling keys.
    if options.fault_injection.is_some() && options.test_pipe.is_none() {
        return Err("--fault-injection requires --test-pipe".to_owned());
    }
    if options.trace_write_delay_ms.is_some() && options.test_pipe.is_none() {
        return Err("--trace-write-delay-ms requires --test-pipe".to_owned());
    }
    Ok(options)
}

/// Restricts the integration-test override to the private namespace generated
/// by `tests/common`. This is deliberately an argument, never an environment
/// variable, so production pipe discovery remains ambient-state free.
fn validate_test_pipe(value: String) -> Result<String, String> {
    let suffix = value
        .strip_prefix(TEST_PIPE_PREFIX)
        .ok_or_else(|| format!("--test-pipe must start with {TEST_PIPE_PREFIX:?}"))?;
    if suffix.is_empty()
        || suffix.len() > 160
        || !suffix
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(
            "--test-pipe must have a non-empty ASCII alphanumeric, '-' or '_' suffix".to_owned(),
        );
    }
    Ok(value)
}

fn record(log: Option<&EventLog>, event: EngineEvent) {
    if let Some(log) = log {
        let _ = log.record(event);
    }
}

/// What `FILE_FLAG_FIRST_PIPE_INSTANCE` reports when the name is already
/// taken. It denies access rather than saying "in use", because from the
/// object manager's point of view we asked to own a name somebody else
/// already owns.
fn is_name_taken(error: &windows::core::Error) -> bool {
    use windows::core::HRESULT;
    use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY};
    let code = error.code();
    code == HRESULT::from_win32(ERROR_ACCESS_DENIED.0)
        || code == HRESULT::from_win32(ERROR_PIPE_BUSY.0)
}

/// Borrows the launching terminal's console so `--verbose` output has
/// somewhere to go. Failure is expected and ignored: started from a logon
/// task there is no parent console, which is exactly the case this binary
/// is built windowless for.
fn attach_parent_console() {
    use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    // SAFETY: no arguments to get wrong, and the only failure mode —
    // having no parent console, or already having one — is reported as an
    // error rather than as undefined behaviour.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

const fn neural_reranker_requested(scope: sakura_core::NeuralRerankerScope) -> bool {
    !matches!(scope, sakura_core::NeuralRerankerScope::Off)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_write_delay_is_bounded_and_requires_an_explicit_fixture_build_and_pipe() {
        let args = |delay: &str| {
            [
                "--test-pipe".to_owned(),
                format!("{TEST_PIPE_PREFIX}trace"),
                "--trace-write-delay-ms".to_owned(),
                delay.to_owned(),
            ]
        };
        assert!(startup_options(["--trace-write-delay-ms".to_owned(), "200".to_owned()]).is_err());
        for invalid in ["0", "10001", "-1", "invalid"] {
            assert!(startup_options(args(invalid)).is_err());
        }
        let result = startup_options(args("200"));
        if sakura_ipc::debug_trace::WRITE_DELAY_FIXTURE_ENABLED {
            assert_eq!(result.unwrap().trace_write_delay_ms, Some(200));
            let mut duplicate = args("200").to_vec();
            duplicate.extend(["--trace-write-delay-ms".to_owned(), "200".to_owned()]);
            assert!(startup_options(duplicate).is_err());
        } else {
            assert!(result.is_err(), "shipping binary cannot arm the fixture");
        }
    }

    #[test]
    fn test_pipe_option_accepts_only_the_private_test_namespace() {
        let pipe = format!("{TEST_PIPE_PREFIX}worker-abc_123");
        assert_eq!(validate_test_pipe(pipe.clone()), Ok(pipe));
        assert!(validate_test_pipe(r"\\.\pipe\SakuraInput".to_owned()).is_err());
        assert!(validate_test_pipe(format!("{TEST_PIPE_PREFIX}has/slash")).is_err());
        assert!(validate_test_pipe(TEST_PIPE_PREFIX.to_string()).is_err());
    }

    #[test]
    fn production_startup_options_do_not_change_pipe_discovery() {
        assert_eq!(
            startup_options(["--verbose".to_owned()]),
            Ok(StartupOptions {
                verbose: true,
                test_pipe: None,
                fault_injection: None,
                trace_write_delay_ms: None,
            })
        );
        assert_eq!(
            startup_options(["--test-pipe".to_owned(), format!("{TEST_PIPE_PREFIX}one")]),
            Ok(StartupOptions {
                verbose: false,
                test_pipe: Some(format!("{TEST_PIPE_PREFIX}one")),
                fault_injection: None,
                trace_write_delay_ms: None,
            })
        );
    }

    #[test]
    fn test_pipe_option_requires_one_valid_unique_value() {
        assert!(startup_options(["--test-pipe".to_owned()]).is_err());
        assert!(startup_options([
            "--test-pipe".to_owned(),
            format!("{TEST_PIPE_PREFIX}one"),
            "--test-pipe".to_owned(),
            format!("{TEST_PIPE_PREFIX}two"),
        ])
        .is_err());
    }

    #[test]
    fn fault_injection_is_accepted_only_beside_a_private_test_pipe() {
        let pipe = format!("{TEST_PIPE_PREFIX}faults");
        let accepted = startup_options([
            "--test-pipe".to_owned(),
            pipe.clone(),
            "--fault-injection".to_owned(),
            "before-dispatch=50".to_owned(),
        ])
        .expect("a plan beside a private pipe is a harness, not a user");
        assert_eq!(accepted.test_pipe.as_deref(), Some(pipe.as_str()));
        assert_eq!(
            accepted
                .fault_injection
                .as_ref()
                .map(|plan| plan.describe()),
            Some("before-dispatch=50ms/every".to_owned())
        );

        // The whole safety argument for shipping the injection points is
        // this line: without a private pipe the process would answer the
        // real session's clients, so it refuses to start at all rather than
        // stalling a real user's keys.
        assert_eq!(
            startup_options([
                "--fault-injection".to_owned(),
                "before-dispatch=50".to_owned(),
            ]),
            Err("--fault-injection requires --test-pipe".to_owned())
        );
    }

    #[test]
    fn a_fault_plan_is_refused_when_it_is_absent_repeated_or_malformed() {
        let pipe = format!("{TEST_PIPE_PREFIX}faults");
        assert!(startup_options([
            "--test-pipe".to_owned(),
            pipe.clone(),
            "--fault-injection".to_owned(),
        ])
        .is_err());
        assert!(startup_options([
            "--test-pipe".to_owned(),
            pipe.clone(),
            "--fault-injection".to_owned(),
            "before-dispatch=50".to_owned(),
            "--fault-injection".to_owned(),
            "during-reply=10".to_owned(),
        ])
        .is_err());
        // A typo that armed nothing would let a stress run report "no input
        // was lost" about a run in which nothing was ever injected.
        assert!(startup_options([
            "--test-pipe".to_owned(),
            pipe,
            "--fault-injection".to_owned(),
            "after-commit=50".to_owned(),
        ])
        .is_err());
    }

    #[test]
    fn off_scope_skips_neural_discovery_and_coordination() {
        use sakura_core::NeuralRerankerScope;

        assert!(!neural_reranker_requested(NeuralRerankerScope::Off));
        assert!(neural_reranker_requested(NeuralRerankerScope::LongTextOnly));
        assert!(neural_reranker_requested(
            NeuralRerankerScope::AllNormalConversions
        ));
    }
}
