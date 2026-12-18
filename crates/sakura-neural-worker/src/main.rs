mod cli;
mod manifest;
mod protocol;
mod sakura_runtime;
mod sakura_scorer;

use sakura_rerank_proto::continuation;
use std::{env, io, path::Path};

fn fatal(message: impl std::fmt::Display) -> ! {
    eprintln!("sakura_neural_worker fatal: {message}");
    std::process::exit(1)
}

struct Models {
    base: sakura_runtime::ModelRuntime,
    continuation: sakura_runtime::continuation::Runtime,
}

fn initialize(model: &Path) -> (String, Models) {
    let validated = manifest::validate(model).unwrap_or_else(|error| fatal(error));
    let base = sakura_runtime::ModelRuntime::load(&validated.model_bytes)
        .unwrap_or_else(|error| fatal(error));
    let continuation =
        sakura_runtime::continuation::Runtime::load(&model.join(continuation::MODEL_FILE))
            .unwrap_or_else(|error| fatal(error));
    (validated.model_hash, Models { base, continuation })
}

fn probe_json(model_hash: &str) -> serde_json::Value {
    serde_json::json!({
        "runtime": "onnxruntime",
        "model": manifest::MODEL_ID,
        "model_sha256": model_hash,
        "contract_version": 2,
        "status": manifest::RUNTIME_STATUS,
        "continuation": {
            "model": continuation::MODEL_ID,
            "model_sha256": continuation::MODEL_SHA256,
            "cutoff": continuation::CUTOFF,
        },
    })
}

fn run_stdio(
    score: impl Fn(
        &protocol::Request,
        &[u8],
        std::time::Instant,
    ) -> Result<Vec<(u64, f32)>, sakura_scorer::Error>,
) {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    loop {
        match protocol::read(&mut input) {
            Ok(Some((request, context))) => {
                let deadline = std::time::Instant::now() + sakura_scorer::REQUEST_DEADLINE;
                let result = score(&request, &context, deadline);
                let write = match result {
                    Ok(scores) => protocol::write_success(&mut output, request.id, &scores),
                    Err(_) => protocol::write_failure(&mut output, request.id),
                };
                if write.is_err() {
                    return;
                }
            }
            Ok(None) => return,
            Err(error) => fatal(error),
        }
    }
}

fn main() {
    let args: Vec<String> = env::args().collect();
    match cli::parse(&args).unwrap_or_else(|error| fatal(error)) {
        cli::Command::SelfTest => {
            assert!(protocol::decode(&[0]).is_err());
            sakura_scorer::self_test().unwrap_or_else(|error| fatal(error));
            sakura_runtime::self_test().unwrap_or_else(|error| fatal(error));
            println!("self-test passed");
        }
        cli::Command::Probe(model) => {
            let (hash, _runtime) = initialize(&model);
            println!("{}", probe_json(&hash));
        }
        cli::Command::Stdio(model) => {
            let (_, runtime) = initialize(&model);
            run_stdio(|request, context, deadline| {
                if context.is_empty() {
                    sakura_scorer::score(request, &runtime.base, deadline)
                } else {
                    // A malformed context cannot silently use the other model's gate.
                    sakura_scorer::continuation_score(
                        request,
                        context,
                        &runtime.continuation,
                        deadline,
                    )
                }
            });
        }
        #[cfg(feature = "continuation-preview")]
        cli::Command::PreviewProbe(model) => {
            let _runtime = sakura_runtime::continuation::Runtime::load(&model.join("model.onnx"))
                .unwrap_or_else(|error| fatal(error));
            println!("{}", sakura_runtime::continuation::probe_json());
        }
        #[cfg(feature = "continuation-preview")]
        cli::Command::PreviewStdio(model) => {
            let runtime = sakura_runtime::continuation::Runtime::load(&model.join("model.onnx"))
                .unwrap_or_else(|error| fatal(error));
            run_stdio(|request, context, deadline| {
                sakura_scorer::continuation_score(request, context, &runtime, deadline)
            });
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn probe_reports_only_runtime_owned_execution_metadata() {
        let value = super::probe_json("abc");
        assert_eq!(
            value,
            serde_json::json!({
                "runtime": "onnxruntime",
                "model": super::manifest::MODEL_ID,
                "model_sha256": "abc",
                "contract_version": 2,
                "status": super::manifest::RUNTIME_STATUS,
                "continuation": {
                    "model": super::continuation::MODEL_ID,
                    "model_sha256": super::continuation::MODEL_SHA256,
                    "cutoff": super::continuation::CUTOFF,
                },
            })
        );
    }
}
