use super::*;
use ring::{
    rand::SystemRandom,
    signature::{self, KeyPair},
};

#[tokio::test]
async fn oidc_validates_signature_audience_and_transfer_binding()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let rng = SystemRandom::new();
    let alg = &signature::ECDSA_P256_SHA256_FIXED_SIGNING;
    let bytes = signature::EcdsaKeyPair::generate_pkcs8(alg, &rng).map_err(|_| "fixture")?;
    let signer =
        signature::EcdsaKeyPair::from_pkcs8(alg, bytes.as_ref(), &rng).map_err(|_| "key")?;
    let point = signer.public_key().as_ref();
    let keys = json!({"keys":[{"kid":"a","use":"sig","alg":"ES256","kty":"EC","crv":"P-256","x":B64.encode(&point[1..33]),"y":B64.encode(&point[33..])}]});
    let client = "oaiapp_test";
    let claims = json!({"iss":ISSUER,"sub":"sub","aud":client,"exp":200,"nonce":"test","email":"fixture@invalid.test"});
    let signed = format!(
        "{}.{}",
        B64.encode(r#"{"alg":"ES256","kid":"a"}"#),
        B64.encode(claims.to_string())
    );
    let sig = signer
        .sign(&rng, signed.as_bytes())
        .map_err(|_| "fixture")?;
    let token = format!("{signed}.{}", B64.encode(sig.as_ref()));
    assert_eq!(verify(&token, client, &keys, 100)?, claims);
    assert!(verify(&format!("{token}invalid"), client, &keys, 100).is_err());
    assert!(verify(&token, "oaiapp_other", &keys, 100).is_err());
    assert!(verify(&token, client, &keys, 206).is_err());
    let mut transfer = json!({"registration":{"clientId":client,"subject":"sub","email":"fixture@invalid.test"},
       "credentials":{"clientId":client,"issuer":ISSUER,"idToken":token,"subject":"sub","email":"fixture@invalid.test","scopes":[SCOPE],"expiresAt":200000,"earliestRefreshAt":null,"refreshToken":null,"accessToken":"synthetic"}});
    validate(&transfer, &keys, 100000)?;
    let (home, service, _) = super::super::tests::fixture()?;
    let shell = service.shell_store();
    profile::adopt(&home.0, "codex", &shell, &transfer)?;
    let reconnect = || profile::reconnect(&home.0, "codex", "chatgpt");
    let readback = reconnect()?;
    assert_eq!(readback["clientId"], client);
    assert!(readback["idTokenHint"] == token);
    assert!(readback.get("accessToken").is_none());
    let mut impostor = transfer.clone();
    impostor["registration"]["subject"] = json!("impostor");
    impostor["credentials"]["subject"] = json!("impostor");
    assert!(profile::adopt(&home.0, "codex", &shell, &impostor).is_err());
    assert!(reconnect()? == readback);
    assert!(profile::active_session(&home.0, "codex", true)?.is_some());
    assert!(profile::active_session(&home.0, "codex", false)?.is_none());
    assert!(reconnect()?.get("idTokenHint").is_none());
    assert_eq!(reconnect()?["clientId"], client);
    transfer["registration"]["subject"] = json!("other");
    assert!(validate(&transfer, &keys, 100000).is_err());
    transfer["registration"]["subject"] = json!("sub");
    transfer["credentials"]["scopes"] = json!([]);
    assert!(validate(&transfer, &keys, 100000).is_err());
    assert!(official("https://auth.openai.com.invalid.test/.well-known/keys").is_err());
    assert!(official("https://attacker@auth.openai.com/.well-known/keys").is_err());
    Ok(())
}

#[test]
fn accepts_only_the_current_loopback_callback() -> Result<()> {
    let target = "http://127.0.0.1:59452/auth/callback";
    let parse = |v: &str| callback(v, target, "fixture");
    let url = format!("{target}?state=fixture&code=synthetic&client_id=oaiapp_test");
    parse(&url)?;
    parse(&url[7..])?;
    for bad in [
        url.replace("59452", "59453"),
        url.replace("fixture", "foreign"),
        format!("{url}&state=fixture"),
        format!("{url}&error=access_denied"),
        url.replace("oaiapp_test", "other"),
        url.replace("127.0.0.1", "foreign.invalid"),
        format!("{url}#fragment"),
    ] {
        assert!(parse(&bad).is_err());
    }
    Ok(())
}

#[tokio::test]
async fn stale_callbacks_do_not_consume_a_one_time_login()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let target = "http://127.0.0.1:60524/auth/callback";
    let (tx, rx) = tokio::sync::oneshot::channel();
    let slot = Mutex::new(Some(login::Pending {
        target: target.into(),
        state: "fixture".into(),
        send: tx,
    }));
    let url = format!("{target}?state=fixture&code=test");
    assert!(login::complete(&slot, &url.replace("fixture", "stale")).is_err());
    login::complete(&slot, &url)?;
    assert!(rx.await?.as_str() == url);
    assert!(login::complete(&slot, &url).is_err());
    Ok(())
}
