//! `adr-db` — the only writer of the adr store (D4).
//!
//! It holds no business rules. Its job is the boundary: one call is one
//! transaction (D5), identity and scope are enforced here, and the logic service
//! reaches this store only over gRPC — never by opening a connection of its own.
//!
//! Stage S2 of `plans/the-adr-module.md` built boot, TLS, the schema and the
//! service stubs. Stage S3 serves `CreateAdr` and `GetAdr`, S4 `ListAdrs`, and S5
//! `TransitionAdr`, `UpdateAdr` and `DeleteAdr`.

#![forbid(unsafe_code)]

pub mod boot;
pub mod digest;
pub mod read;
pub mod rotate;
pub mod schema;
pub mod service;
pub mod sql;
pub mod txn;
pub mod write;

/// Generated from the vendored contract (D16, D70).
///
/// The module tree MIRRORS the protobuf package path, and has to: generated
/// cross-package references are emitted as `super::super::common::v1::Meta`, so
/// a flattened tree fails to compile with an error that points at generated code
/// rather than at this file.
///
/// `doc_lazy_continuation` is allowed because prost copies proto comments into
/// doc comments verbatim, and the v22 contract's wrapped list items fail that
/// lint in code this crate does not write.
#[allow(clippy::doc_lazy_continuation)]
pub mod pb {
    pub mod yadgar {
        pub mod common {
            pub mod v1 {
                tonic::include_proto!("yadgar.common.v1");
            }
        }
        pub mod adr {
            pub mod v1 {
                tonic::include_proto!("yadgar.adr.v1");
            }
        }
    }
}
