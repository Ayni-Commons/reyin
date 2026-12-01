//! End-to-end multi-tenant workspace creation over the WebSocket transport.
//!
//! The creation endpoint accepts a single workspace_create frame, the tenant
//! manager persists the workspace and the ticket id, and the same workspace can
//! then be served by a normal hub. A replayed creation ticket is refused.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use ed25519_dalek::{Signer, SigningKey};
use reyin_sync::client::{KeyStore, MemoryKeyStore, SyncClient};
use reyin_sync::store::Store;
use reyin_sync::tenant::TenantManager;
use reyin_sync::tickets::TicketVerifier;
use reyin_sync::transport::{ClientTransport, HubServer, TenantServer, bind_hub};
use serde_json::json;
use sha2::{Digest, Sha256};

fn b64(data: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in data {
        buffer = (buffer << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 6 {
            bits -= 6;
            out.push(ALPHABET[((buffer >> bits) & 63) as usize] as char);
        }
    }
    if bits > 0 {
        buffer <<= 6 - bits;
        out.push(ALPHABET[(buffer & 63) as usize] as char);
    }
    out
}

fn creation_ticket(issuer: &SigningKey, device: &[u8; 32], audience: &str, jti: &str) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let digest = Sha256::digest(device);
    let header = b64(json!({"alg": "EdDSA", "kid": "issuer"})
        .to_string()
        .as_bytes());
    let claims = json!({
        "aud": audience,
        "sub": digest.iter().map(|b| format!("{b:02x}")).collect::<String>(),
        "purpose": "create",
        "jti": jti,
        "exp": now + 600
    });
    let payload = b64(json!(claims).to_string().as_bytes());
    let signed = format!("{header}.{payload}");
    let signature = issuer.sign(signed.as_bytes());
    format!("{signed}.{}", b64(&signature.to_bytes()))
}

fn member_ticket(
    issuer: &SigningKey,
    device: &[u8; 32],
    workspace: reyin_sync::ids::WorkspaceId,
    jti: &str,
) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let digest = Sha256::digest(device);
    let header = b64(json!({"alg": "EdDSA", "kid": "issuer"})
        .to_string()
        .as_bytes());
    let claims = json!({
        "aud": "hub.example",
        "sub": digest.iter().map(|b| format!("{b:02x}")).collect::<String>(),
        "ws": workspace.to_string(),
        "jti": jti,
        "exp": now + 600
    });
    let payload = b64(json!(claims).to_string().as_bytes());
    let signed = format!("{header}.{payload}");
    let signature = issuer.sign(signed.as_bytes());
    format!("{signed}.{}", b64(&signature.to_bytes()))
}

fn jwks(issuer: &SigningKey) -> String {
    json!({"keys": [{"key_ops": ["verify"], "kty": "OKP", "crv": "Ed25519", "kid": "issuer", "x": b64(issuer.verifying_key().as_bytes())}]})
        .to_string()
}

#[tokio::test]
async fn creates_a_tenant_over_websockets_then_serves_it() {
    let dir = tempfile::tempdir().unwrap();
    let issuer = SigningKey::from_bytes(&[21u8; 32]);
    let verifier = Arc::new(TicketVerifier::from_jwks_json(&jwks(&issuer), "hub.example").unwrap());
    let manager = Arc::new(TenantManager::open(dir.path().join("tenants"), verifier).unwrap());
    let listener = bind_hub("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(TenantServer::new(Arc::clone(&manager)).serve(listener));

    let keystore: Arc<dyn KeyStore> = Arc::new(MemoryKeyStore::new());
    let client = SyncClient::create_workspace(
        Store::open_in_memory().unwrap(),
        Arc::clone(&keystore),
        "creator",
    )
    .unwrap();
    let workspace = client.workspace_info().id;
    assert!(!manager.is_registered(workspace));

    let url = format!("ws://{address}/sync");
    let ticket = creation_ticket(&issuer, &client.ed25519_public(), "hub.example", "create-1");
    let mut socket = ClientTransport::connect(&url, None).await.unwrap();
    assert_eq!(
        socket.create_workspace(&client, &ticket).await.unwrap(),
        workspace
    );
    assert!(manager.is_registered(workspace));
    assert_eq!(manager.registry()[0].root_ed25519, client.ed25519_public());

    // Serving the new tenant works with the normal hub transport: the creator
    // authenticates from the roster the tenant store installed. A tenant hub
    // must enforce hub access tickets exactly like an embedded hub (review H1).
    let hub = Arc::new(manager.open_hub(workspace).unwrap());
    assert!(
        hub.ticket_verifier().is_some(),
        "a tenant hub must carry the manager's ticket verifier"
    );
    assert_eq!(hub.workspace_id(), workspace);
    let hub_listener = bind_hub("127.0.0.1:0").await.unwrap();
    let hub_address = hub_listener.local_addr().unwrap();
    tokio::spawn(HubServer::new(Arc::clone(&hub)).serve(hub_listener));
    let hub_url = format!("ws://{hub_address}/sync");
    let mut client = client;

    // (c) a valid member ticket for this workspace connects and pulls.
    let member_jwt = member_ticket(&issuer, &client.ed25519_public(), workspace, "member-valid");
    client.set_ticket(Some(member_jwt));
    let mut member = ClientTransport::connect(&hub_url, None).await.unwrap();
    member.handshake(&client).await.unwrap();
    member.pull(&mut client).await.unwrap();

    // (a) a connection without a ticket is refused.
    client.set_ticket(None);
    let mut unticketed = ClientTransport::connect(&hub_url, None).await.unwrap();
    unticketed.handshake(&client).await.unwrap();
    assert!(
        unticketed.pull(&mut client).await.is_err(),
        "a tenant hub accepted a member connection without a ticket"
    );

    // (b) a ticket for another workspace is refused.
    let other_workspace = reyin_sync::ids::WorkspaceId::random();
    client.set_ticket(Some(member_ticket(
        &issuer,
        &client.ed25519_public(),
        other_workspace,
        "member-wrong-ws",
    )));
    let mut wrong_workspace = ClientTransport::connect(&hub_url, None).await.unwrap();
    wrong_workspace.handshake(&client).await.unwrap();
    assert!(
        wrong_workspace.pull(&mut client).await.is_err(),
        "a tenant hub accepted a ticket for another workspace"
    );
    client.set_ticket(None);

    // The same creation ticket cannot create a second workspace.
    let mut replay = ClientTransport::connect(&url, None).await.unwrap();
    let error = replay
        .create_workspace(&client, &ticket)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("already been used") || error.contains("already registered"),
        "{error}"
    );

    // A creation connection that sends a member frame is refused.
    let mut rejected = ClientTransport::connect(&url, None).await.unwrap();
    let Some(reyin_sync::codec::Frame::Challenge { .. }) = rejected.recv().await.unwrap() else {
        panic!("expected a challenge");
    };
    rejected
        .send(&reyin_sync::codec::Frame::Pull { since: 0 })
        .await
        .unwrap();
    let response = rejected.recv().await.unwrap();
    assert!(
        matches!(
            response,
            Some(reyin_sync::codec::Frame::Error { .. }) | None
        ),
        "{response:?}"
    );
}

#[tokio::test]
async fn a_tenant_hub_requires_a_valid_workspace_ticket() {
    // Review H1: a manager-opened tenant hub must enforce member tickets; no
    // ticket and a ticket for another workspace are refused, a valid one works.
    let dir = tempfile::tempdir().unwrap();
    let issuer = SigningKey::from_bytes(&[23u8; 32]);
    let verifier = Arc::new(TicketVerifier::from_jwks_json(&jwks(&issuer), "hub.example").unwrap());
    let manager = Arc::new(TenantManager::open(dir.path().join("tenants"), verifier).unwrap());
    let keystore: Arc<dyn KeyStore> = Arc::new(MemoryKeyStore::new());
    let mut client = SyncClient::create_workspace(
        Store::open_in_memory().unwrap(),
        Arc::clone(&keystore),
        "creator",
    )
    .unwrap();
    let workspace = client.workspace_info().id;
    let nonce = [7u8; 32];
    let create_jwt = creation_ticket(
        &issuer,
        &client.ed25519_public(),
        "hub.example",
        "member-test-create",
    );
    let reyin_sync::codec::Frame::WorkspaceCreate {
        workspace: created_workspace,
        record,
        record_sig,
        proof,
        ticket,
    } = client.workspace_create_frame(&nonce, &create_jwt).unwrap()
    else {
        panic!("expected a workspace_create frame");
    };
    manager
        .create_workspace(
            reyin_sync::tenant::WorkspaceCreation {
                workspace: created_workspace,
                record,
                record_sig,
                proof,
                ticket,
            },
            &nonce,
        )
        .unwrap();
    let hub = Arc::new(manager.open_hub(workspace).unwrap());
    assert!(hub.ticket_verifier().is_some());
    let listener = bind_hub("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(HubServer::new(Arc::clone(&hub)).serve(listener));
    let url = format!("ws://{address}/sync");

    // (c) a valid member ticket connects and pulls.
    client.set_ticket(Some(member_ticket(
        &issuer,
        &client.ed25519_public(),
        workspace,
        "member-ok",
    )));
    let mut member = ClientTransport::connect(&url, None).await.unwrap();
    member.handshake(&client).await.unwrap();
    member.pull(&mut client).await.unwrap();

    // (a) no ticket is refused.
    client.set_ticket(None);
    let mut missing = ClientTransport::connect(&url, None).await.unwrap();
    missing.handshake(&client).await.unwrap();
    assert!(missing.pull(&mut client).await.is_err());

    // (b) a ticket for another workspace is refused.
    client.set_ticket(Some(member_ticket(
        &issuer,
        &client.ed25519_public(),
        reyin_sync::ids::WorkspaceId::random(),
        "member-wrong",
    )));
    let mut wrong = ClientTransport::connect(&url, None).await.unwrap();
    wrong.handshake(&client).await.unwrap();
    assert!(wrong.pull(&mut client).await.is_err());
}

#[tokio::test]
async fn a_second_workspace_creation_is_independent() {
    let dir = tempfile::tempdir().unwrap();
    let issuer = SigningKey::from_bytes(&[22u8; 32]);
    let verifier = Arc::new(TicketVerifier::from_jwks_json(&jwks(&issuer), "hub.example").unwrap());
    let manager = Arc::new(TenantManager::open(dir.path().join("tenants"), verifier).unwrap());
    let listener = bind_hub("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(TenantServer::new(Arc::clone(&manager)).serve(listener));
    let url = format!("ws://{address}/sync");
    let keystore: Arc<dyn KeyStore> = Arc::new(MemoryKeyStore::new());
    let first = SyncClient::create_workspace(
        Store::open_in_memory().unwrap(),
        Arc::clone(&keystore),
        "first",
    )
    .unwrap();
    let second = SyncClient::create_workspace(
        Store::open_in_memory().unwrap(),
        Arc::clone(&keystore),
        "second",
    )
    .unwrap();
    for (client, jti) in [(&first, "create-a"), (&second, "create-b")] {
        let ticket = creation_ticket(&issuer, &client.ed25519_public(), "hub.example", jti);
        let mut socket = ClientTransport::connect(&url, None).await.unwrap();
        socket.create_workspace(client, &ticket).await.unwrap();
    }
    assert_eq!(manager.registry().len(), 2);
    assert!(manager.is_registered(first.workspace_info().id));
    assert!(manager.is_registered(second.workspace_info().id));
    let error = manager.unregister(second.workspace_info().id).unwrap();
    assert!(error);
    let report = manager.cleanup_unregistered().unwrap();
    assert_eq!(report.removed, vec![second.workspace_info().id]);
    assert!(manager.is_registered(first.workspace_info().id));
}
