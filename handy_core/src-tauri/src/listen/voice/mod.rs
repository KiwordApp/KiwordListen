// Voice identity pipeline: feature extraction, embedding and clustering
// (design D9; implemented incrementally per tasks 3.4+).

pub mod cluster;
pub mod embedding;
pub mod fbank;
pub mod identity;
pub(crate) mod naming;
pub(crate) mod profiles;
pub(crate) mod window;
