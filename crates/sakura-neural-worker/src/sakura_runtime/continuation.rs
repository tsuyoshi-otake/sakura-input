//! Research.5 continuation graph, verified against the same pin in both modes.
use std::{env, fs::File, io::Read, path::Path, sync::Mutex, time::Instant};

use ort::{session::Session, value::Tensor};
use sakura_rerank_proto::continuation::{MODEL_BYTES, MODEL_SHA256};
use sha2::{Digest, Sha256};

use super::{
    check_deadline, extract_scores, find_exact, load_session, validate_inputs, ElementType, Error,
    Inputs, TensorMetadata, FEATURE_DIM, SURFACE_LENGTH, TOP_K,
};

#[cfg(feature = "continuation-preview")]
pub(crate) fn probe_json() -> serde_json::Value {
    use sakura_rerank_proto::continuation::{CUTOFF, MODEL_ID};
    serde_json::json!({
        "runtime": "onnxruntime",
        "model": MODEL_ID,
        "model_sha256": MODEL_SHA256,
        "status": "local_research_only",
        "cutoff": CUTOFF,
    })
}

fn verified_bytes(source: impl Read) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::with_capacity(MODEL_BYTES + 1);
    source
        .take((MODEL_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::ContinuationModel)?;
    if bytes.len() != MODEL_BYTES || format!("{:x}", Sha256::digest(&bytes)) != MODEL_SHA256 {
        return Err(Error::ContinuationModel);
    }
    Ok(bytes)
}

fn validate_contract(
    inputs: &[TensorMetadata<'_>],
    outputs: &[TensorMetadata<'_>],
) -> Result<(), Error> {
    // The leading dimension here is sequence length, never the v2 batch axis.
    let expected = [
        ("context", ElementType::I64, &[-1][..]),
        ("candidates", ElementType::I64, &[6, 32][..]),
        ("lengths", ElementType::I64, &[6][..]),
        ("local", ElementType::F32, &[6, 7][..]),
    ];
    if inputs.len() != expected.len() || outputs.len() != 1 {
        return Err(Error::SessionContract);
    }
    for (name, element, shape) in expected {
        let input = find_exact(inputs, name).ok_or(Error::SessionContract)?;
        if input.element != element || input.shape != shape {
            return Err(Error::SessionContract);
        }
    }
    let output = &outputs[0];
    if output.name != "scores" || output.element != ElementType::F32 || output.shape != [1, 6] {
        return Err(Error::SessionContract);
    }
    Ok(())
}

pub(crate) struct Runtime {
    session: Mutex<Session>,
}

impl Runtime {
    pub(crate) fn load(path: &Path) -> Result<Self, Error> {
        let file = File::open(path).map_err(|_| Error::ContinuationModel)?;
        let metadata = file.metadata().map_err(|_| Error::ContinuationModel)?;
        if !metadata.is_file() || metadata.len() != MODEL_BYTES as u64 {
            return Err(Error::ContinuationModel);
        }
        let bytes = verified_bytes(file)?;
        let executable = env::current_exe().map_err(|_| Error::CurrentExecutable)?;
        let session = load_session(&bytes, &executable, validate_contract)?;
        Ok(Self { session })
    }

    pub(crate) fn scores(
        &self,
        inputs: &Inputs,
        encoded: &[u8],
        deadline: Instant,
    ) -> Result<Vec<f32>, Error> {
        check_deadline(deadline)?;
        validate_inputs(inputs)?;
        let context =
            sakura_rerank_proto::continuation::decode(encoded).map_err(|_| Error::InputContract)?;
        let mut session = self.session.lock().map_err(|_| Error::SessionLock)?;
        check_deadline(deadline)?;
        let context =
            Tensor::from_array(([context.len()], context)).map_err(|_| Error::Inference)?;
        let candidates =
            Tensor::from_array(([TOP_K, SURFACE_LENGTH], inputs.candidate_ids.clone()))
                .map_err(|_| Error::Inference)?;
        let lengths = Tensor::from_array(([TOP_K], inputs.candidate_lengths.clone()))
            .map_err(|_| Error::Inference)?;
        let local = Tensor::from_array(([TOP_K, FEATURE_DIM], inputs.features.clone()))
            .map_err(|_| Error::Inference)?;
        let outputs = session
            .run(ort::inputs![
                "context" => context,
                "candidates" => candidates,
                "lengths" => lengths,
                "local" => local,
            ])
            .map_err(|_| Error::Inference)?;
        extract_scores(&outputs, deadline)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_bytes_reject_short_changed_and_unbounded_sources() {
        assert_eq!(verified_bytes(&b""[..]), Err(Error::ContinuationModel));
        let changed = std::io::repeat(0).take(MODEL_BYTES as u64);
        assert_eq!(verified_bytes(changed), Err(Error::ContinuationModel));
        let mut oversized = std::io::repeat(0).take(MODEL_BYTES as u64 + 2);
        assert_eq!(
            verified_bytes(&mut oversized),
            Err(Error::ContinuationModel)
        );
        assert_eq!(oversized.limit(), 1);
    }

    #[test]
    fn only_the_continuation_contract_allows_a_dynamic_context_axis() {
        let mut inputs = [
            TensorMetadata {
                name: "context",
                element: ElementType::I64,
                shape: &[-1],
            },
            TensorMetadata {
                name: "candidates",
                element: ElementType::I64,
                shape: &[6, 32],
            },
            TensorMetadata {
                name: "lengths",
                element: ElementType::I64,
                shape: &[6],
            },
            TensorMetadata {
                name: "local",
                element: ElementType::F32,
                shape: &[6, 7],
            },
        ];
        let mut outputs = [TensorMetadata {
            name: "scores",
            element: ElementType::F32,
            shape: &[1, 6],
        }];
        assert_eq!(validate_contract(&inputs, &outputs), Ok(()));
        inputs[0].shape = &[1];
        assert_eq!(
            validate_contract(&inputs, &outputs),
            Err(Error::SessionContract)
        );
        inputs[0].shape = &[-1];
        outputs[0].shape = &[6];
        assert_eq!(
            validate_contract(&inputs, &outputs),
            Err(Error::SessionContract)
        );
    }
}
