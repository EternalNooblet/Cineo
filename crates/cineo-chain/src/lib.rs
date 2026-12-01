//! Shot chain (`studio.shot-chain/1`) domain rules: the document, its apply
//! verbs and the computed status. The HTTP routes and the project files live in
//! `cineo-api::chain`; this crate is pure and holds no I/O.

pub mod document;
pub mod ops;
pub mod status;

pub use document::{
    canonical, check_chain, check_envelope, error_body, error_hint, inputs_of, inputs_sha256,
    new_chain, new_chain_id, new_mark_id, ops_sha256, payload, requests_payload, sha256_hex,
    shot_frame, take_record, valid_chain_id, valid_image_job_id, valid_mark_id, valid_request_id,
    valid_sha256, valid_shot_id, ChainError, ENVELOPE_SCHEMA, KEEP_REQUESTS, KEEP_REVISIONS,
    LABEL_MAX, MAX_BYTES, MAX_MARKS, MAX_TAKES, REASON_MAX, REQUESTS_MAX_BYTES, REQUESTS_SCHEMA,
    SCHEMA,
};
pub use ops::{apply, check_ops, Env, VERBS};
pub use status::{base_reasons, compute, mark_status, take_why};
