//! `AdrDbService`: the RPC surface and its instrumentation.
//!
//! STAGE S4 SERVES `CreateAdr`, `GetAdr` AND `ListAdrs` (`plans/the-adr-module.md`):
//! `src/write.rs` and `src/read.rs`. The other three still answer
//! `UNIMPLEMENTED`: S5 serves `TransitionAdr`, `UpdateAdr` and `DeleteAdr`. Every handler starts a `Call` (D67), so a stub
//! is observed like the RPC that replaces it.
//!
//! Every handler that takes a connection bounds its pool wait by the caller's
//! `grpc-timeout` (`Deadline::of`, ADR-1019; `src/txn.rs`).
//!
//! NO CALLER GATE: `networkPolicy.clients` (`[adr]`) is the admission rule.

use sqlx::MySqlPool;
use tonic::{Request, Response, Status};
use yadgar_dial::Deadline;
use yadgar_telemetry::estimator::Class;
use yadgar_telemetry::grpc::status_name;
use yadgar_telemetry::observe::{Call, Outcome};
use yadgar_telemetry::pb::yadgar::telemetry::v1::Kind;

use crate::boot::WriteConfig;
use crate::pb::yadgar::adr::v1::adr_db_service_server::AdrDbService;
use crate::pb::yadgar::adr::v1::*;
use crate::pb::yadgar::common::v1::Scope;

/// This service's name, on every telemetry record and on the rotation watcher's
/// gauges. ONE spelling, because a dashboard selects on it.
pub const SERVICE: &str = "adr-db";

pub struct AdrDb {
    pub(crate) pool: MySqlPool,
    /// The seed and the PROJECT arm, read once at boot (`boot::write_config`).
    pub(crate) config: WriteConfig,
}

impl AdrDb {
    pub fn new(pool: MySqlPool, config: WriteConfig) -> Self {
        Self { pool, config }
    }

    /// The pool every RPC runs its one transaction on (D5).
    pub fn pool(&self) -> &MySqlPool {
        &self.pool
    }
}

/// Copy the scope fields a record needs, before the request is consumed.
///
/// Empty strings when the scope is absent: telemetry must never be the thing
/// that fails a request (D67).
fn tel_scope(scope: &Option<Scope>) -> yadgar_telemetry::observe::Scope {
    let field = |f: fn(&Scope) -> &String| scope.as_ref().map(f).cloned().unwrap_or_default();
    yadgar_telemetry::observe::Scope {
        request_id: field(|s| &s.request_id),
        instance_id: field(|s| &s.instance_id),
        user_id: field(|s| &s.user_id),
        project_id: field(|s| &s.project_id),
    }
}

/// What a handler records on success.
fn envelope<T: prost::Message + std::fmt::Debug>(response: &T) -> Outcome {
    Outcome {
        status: "OK",
        payload: format!("{response:?}"),
        encoded_bytes: Some(prost::Message::encoded_len(response) as u64),
        class: Class::Envelope,
        rows: 1,
        ..Default::default()
    }
}

/// The stub's answer: `UNIMPLEMENTED`, naming the RPC and the stage that
/// serves it.
pub fn not_yet<T>(rpc: &str, stage: &str) -> Result<T, Status> {
    Err(Status::unimplemented(format!(
        "{rpc} is not served yet: adr-db serves it from stage {stage}"
    )))
}

/// One stub: start a `Call` for `rpc`, answer `not_yet`, record the outcome.
async fn stub<T: prost::Message + std::fmt::Debug>(
    rpc: &'static str,
    kind: Kind,
    scope: &Option<Scope>,
    stage: &'static str,
) -> Result<Response<T>, Status> {
    let call = Call::start(SERVICE, rpc, kind, tel_scope(scope));
    call.run(async move { not_yet(rpc, stage) }, envelope, status_name)
        .await
        .map(Response::new)
}

#[tonic::async_trait]
impl AdrDbService for AdrDb {
    async fn create_adr(
        &self,
        request: Request<CreateAdrRequest>,
    ) -> Result<Response<CreateAdrResponse>, Status> {
        let deadline = Deadline::of(&request);
        let req = request.into_inner();
        let call = Call::start(SERVICE, "CreateAdr", Kind::Write, tel_scope(&req.scope));
        call.run(
            async move { self.create(req, deadline).await },
            envelope,
            status_name,
        )
        .await
        .map(Response::new)
    }

    async fn update_adr(
        &self,
        request: Request<UpdateAdrRequest>,
    ) -> Result<Response<UpdateAdrResponse>, Status> {
        let req = request.into_inner();
        stub("UpdateAdr", Kind::Write, &req.scope, "S5").await
    }

    async fn get_adr(
        &self,
        request: Request<GetAdrRequest>,
    ) -> Result<Response<GetAdrResponse>, Status> {
        let deadline = Deadline::of(&request);
        let req = request.into_inner();
        let call = Call::start(SERVICE, "GetAdr", Kind::Read, tel_scope(&req.scope));
        call.run(
            async move { self.get(req, deadline).await },
            envelope,
            status_name,
        )
        .await
        .map(Response::new)
    }

    async fn list_adrs(
        &self,
        request: Request<ListAdrsRequest>,
    ) -> Result<Response<ListAdrsResponse>, Status> {
        let deadline = Deadline::of(&request);
        let req = request.into_inner();
        let call = Call::start(SERVICE, "ListAdrs", Kind::Read, tel_scope(&req.scope));
        call.run(
            async move { self.list(req, deadline).await },
            envelope,
            status_name,
        )
        .await
        .map(Response::new)
    }

    async fn delete_adr(
        &self,
        request: Request<DeleteAdrRequest>,
    ) -> Result<Response<DeleteAdrResponse>, Status> {
        let req = request.into_inner();
        stub("DeleteAdr", Kind::Write, &req.scope, "S5").await
    }

    async fn transition_adr(
        &self,
        request: Request<TransitionAdrRequest>,
    ) -> Result<Response<TransitionAdrResponse>, Status> {
        let req = request.into_inner();
        stub("TransitionAdr", Kind::Write, &req.scope, "S5").await
    }
}
