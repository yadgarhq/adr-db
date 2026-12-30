//! Every RPC of `AdrDbService` is served (stage S2, criterion 8 was the stubs).
//! S3 replaced the `CreateAdr` and `GetAdr` stubs, S4 the `ListAdrs` stub and S5
//! the other three, so none answers `UNIMPLEMENTED` and a method the proto does
//! not declare still does.
//!
//! The server under test is the generated `AdrDbServiceServer` around
//! `AdrDb`, the same pair `main` serves, on a real socket. The client
//! names each method by its full gRPC path, so the test also holds the paths
//! to the vendored proto (`yadgar.adr.v1`, PROTO_VERSION).
//!
//! The pool is lazy and never connects: a request with no scope is refused
//! before any store read.

use tokio_stream::wrappers::TcpListenerStream;
use tonic::codegen::http::uri::PathAndQuery;
use tonic::transport::{Channel, Endpoint, Server};
use tonic::{Code, Request};
use tonic_prost::ProstCodec;
use yadgar_adr_db::boot::{ProjectArm, Seed, WriteConfig};
use yadgar_adr_db::pb::yadgar::adr::v1::adr_db_service_server::AdrDbServiceServer;
use yadgar_adr_db::pb::yadgar::adr::v1::*;
use yadgar_adr_db::service::AdrDb;

const PACKAGE_SERVICE: &str = "/yadgar.adr.v1.AdrDbService";

/// Serve the stubs on a fresh loopback port and return a channel to them.
async fn serve() -> Channel {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let pool = sqlx::mysql::MySqlPoolOptions::new()
        .connect_lazy("mysql://unused@127.0.0.1:1/unused")
        .expect("a lazy pool never connects");
    tokio::spawn(
        Server::builder()
            .add_service(AdrDbServiceServer::new(AdrDb::new(
                pool,
                WriteConfig {
                    seed: Seed::Unseeded,
                    arm: ProjectArm::Off,
                },
            )))
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );
    Endpoint::from_shared(format!("http://{addr}"))
        .expect("endpoint")
        .connect()
        .await
        .expect("connect")
}

/// Call `method` with `request` and return the status code it answered.
async fn call<Req, Resp>(channel: &Channel, method: &str, request: Req) -> (Code, String)
where
    Req: prost::Message + Send + Sync + 'static,
    Resp: prost::Message + Default + Send + Sync + 'static,
{
    let mut grpc = tonic::client::Grpc::new(channel.clone());
    grpc.ready().await.expect("ready");
    let path = PathAndQuery::try_from(format!("{PACKAGE_SERVICE}/{method}")).expect("path");
    let answer = grpc
        .unary::<Req, Resp, _>(Request::new(request), path, ProstCodec::default())
        .await;
    match answer {
        Ok(_) => (Code::Ok, String::new()),
        Err(status) => (status.code(), status.message().to_string()),
    }
}

/// Each declared RPC, called with an empty request: no scope.
async fn answers(ch: &Channel) -> Vec<(&'static str, (Code, String))> {
    vec![
        (
            "CreateAdr",
            call::<_, CreateAdrResponse>(ch, "CreateAdr", CreateAdrRequest::default()).await,
        ),
        (
            "UpdateAdr",
            call::<_, UpdateAdrResponse>(ch, "UpdateAdr", UpdateAdrRequest::default()).await,
        ),
        (
            "GetAdr",
            call::<_, GetAdrResponse>(ch, "GetAdr", GetAdrRequest::default()).await,
        ),
        (
            "ListAdrs",
            call::<_, ListAdrsResponse>(ch, "ListAdrs", ListAdrsRequest::default()).await,
        ),
        (
            "DeleteAdr",
            call::<_, DeleteAdrResponse>(ch, "DeleteAdr", DeleteAdrRequest::default()).await,
        ),
        (
            "TransitionAdr",
            call::<_, TransitionAdrResponse>(ch, "TransitionAdr", TransitionAdrRequest::default())
                .await,
        ),
    ]
}

/// S5 serves the last three RPCs: each of the six refuses a request with no
/// scope as `INVALID_ARGUMENT`, before any store read, and none answers
/// `UNIMPLEMENTED` any more.
#[tokio::test]
async fn all_six_rpcs_are_served() {
    let ch = serve().await;
    let answers = answers(&ch).await;
    assert_eq!(answers.len(), 6, "the six RPCs the proto declares");
    for (method, (code, message)) in answers {
        assert_eq!(code, Code::InvalidArgument, "{method}: {message}");
        assert!(message.contains("scope"), "{method}: {message}");
    }
}

/// A method the proto does not declare is refused by the generated router,
/// also as `UNIMPLEMENTED`: the six above are the declared ones, and the router
/// knows no other.
#[tokio::test]
async fn an_undeclared_method_is_unimplemented_too() {
    let ch = serve().await;
    let (code, _) = call::<_, GetAdrResponse>(&ch, "Probe", GetAdrRequest::default()).await;
    assert_eq!(code, Code::Unimplemented);
}
