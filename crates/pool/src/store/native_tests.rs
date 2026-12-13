//! Each case runs against an empty pool in its own process. Compare
//! sign-ins without putting the records in the test's failure output.
use super::*;
#[path = "writer_tests.rs"]
mod writer_tests;
use crate::{
    host::{Ask, answer},
    model::Credential,
    ownership::{self, native::{Account as Target, Failure}},
};
use serde_json::{Value, json};

fn pool() -> Arc<Shared> {
    pool_with_listener(&std::net::TcpListener::bind("127.0.0.1:0").unwrap())
}

fn pool_with_listener(listener: &std::net::TcpListener) -> Arc<Shared> {
    let store = fixture("default");
    let mut saved = Saved::default();
    saved.accounts.push(Account::new("sam".into(), "sam".into(), Provider::Codex));
    saved.credentials.insert("sam".into(), Credential {
        access: "fictional parked access".into(), refresh: Some("fictional parked refresh".into()), expires_at: None, account_id: None,
    });
    store.save(&saved).unwrap();
    crate::clients::require_accounts(true).unwrap();
    let row = json!({"mode": "account_pool", "generation": 3, "parked":[]});
    let mut doc = json!({"programs":{"agy":row, "claude":row, "codex":row}});
    doc["programs"]["codex"]["parked"] = json!(["sam"]);
    store.write_ownership(&serde_json::to_vec(&doc).unwrap()).unwrap();
    open_at(store, saved, listener)
}

fn open(store: Store, saved: Saved) -> Arc<Shared> {
    open_at(store, saved, &std::net::TcpListener::bind("127.0.0.1:0").unwrap())
}

fn open_at(store: Store, saved: Saved, listener: &std::net::TcpListener) -> Arc<Shared> {
    ownership::start();
    Shared::new(saved, Some(store), Upstreams::fake(&format!("http://{}", listener.local_addr().unwrap())), || {})
}

fn codex() -> Value {
    use base64::Engine as _;
    let claims = json!({
        "email":"sam@example.invalid", "iss":"https://issuer.invalid", "client_id":"fictional client",
        "https://api.openai.com/auth":{"chatgpt_account_id":"sam workspace","chatgpt_user_id":"sam user","login_owner_id":"sam owner"}
    });
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
    json!({
        "auth_mode":"chatgpt", "OPENAI_API_KEY":null, "last_refresh":"2031-01-01T00:00:00Z",
        "tokens":{
            "account_id":"sam workspace","login_owner_id":"sam owner",
            "oauth_provenance":{"issuer":"https://issuer.invalid","client_id":"fictional client"},
            "id_token":format!("fictional.{payload}.unsigned"), "access_token":"fictional access", "refresh_token":"fictional codex refresh",
            "future_field":"retained"
        }
    })
}

fn claude() -> (Value, Value) {
    let auth = json!({"claudeAiOauth":{
        "accountUuid":"ana", "organizationUuid":"studio",
        "accessToken":"fictional claude access", "refreshToken":"fictional claude refresh",
        "expiresAt":1924992000000_u64, "refreshTokenExpiresAt":1925100000000_u64,
        "scopes":["fictional scope"], "subscriptionType":"fictional plan", "rateLimitTier":"fictional tier"
    }});
    let metadata = json!({
        "oauthAccount":{"accountUuid":"ana","organizationUuid":"studio","emailAddress":"ana@example.invalid","displayName":"Ana","workspaceRole":"owner"},
        "knownAccounts":{"ana":{"emailAddress":"ana@example.invalid","organizations":{"studio":{"organizationName":"Studio"}}}}
    });
    (auth, metadata)
}

fn agy() -> Value {
    json!({"auth_method":"consumer","id_token_email":"kim@example.invalid",
        "token":{"access_token":"fictional agy access","refresh_token":"fictional agy refresh","token_type":"Bearer",
                 "expiry":"2031-01-01T00:00:00Z", "expires_in":3600, "future_field":"retained"}})
}

const SAM: Target = Target { provider: Provider::Codex, generation: 3, id: "0000000000000001" };
const ANA: Target = Target { provider: Provider::Claude, generation: 3, id: "0000000000000002" };
const KIM: Target = Target { provider: Provider::Antigravity, generation: 3, id: "0000000000000003" };

#[test]
#[ignore = "live: whole native sign-ins survive a private pool restart"]
fn a_native_sign_in_retains_only_the_matching_account_after_restart() {
    let name = "native_tests::a_native_sign_in_retains_only_the_matching_account_after_restart";
    let Ok(case) = std::env::var("POOL_TEST_CASE") else { return isolated(name, "default") };
    let (auth, mut profile) = claude();
    if case == "reopen" {
        assert_eq!(path(), std::env::temp_dir().join("config/olo/pool.vault"));
        let (store, saved) = Store::open().unwrap();
        assert!(saved.credentials.len() == 1 && saved.credentials["sam"].access == "fictional parked access");
        let pool = open(store, saved);
        let ana = ANA.read(&pool).unwrap();
        assert!(ana.metadata.as_ref() == Some(&profile) && ana.auth == auth, "Claude lost the pair or kept unrelated settings");
        assert!(KIM.read(&pool).unwrap().auth == agy(), "agy lost native fields");
        assert!(SAM.read(&pool).unwrap().auth == codex(), "Codex lost native fields");
        for ask in [Ask::Status, Ask::View { running: false }] {
            let reply = answer(&pool, ask).to_string();
            for private in ["fictional", "example.invalid", "oauthAccount", "sam owner", KIM.id] {
                assert!(!reply.contains(private), "a sign-in escaped in a pool reply");
            }
        }
        return;
    }
    let pool = pool();
    profile["knownAccounts"]["ana"]["organizations"]["other"] = json!({"organizationName":"Other"});
    profile["knownAccounts"]["sam"] = json!({"emailAddress":"sam@example.invalid"});
    profile["userID"] = "personal".into();
    profile["projects"] = json!({"personal":true});
    assert_eq!(ANA.save(&pool, "save-ana", None, auth, Some(profile)), Ok(1));
    assert_eq!(SAM.save(&pool, "save-sam", None, codex(), None), Ok(1));
    assert_eq!(KIM.save(&pool, "save-kim", None, agy(), None), Ok(1));
    drop(pool);

    let file = path().with_file_name(OWNERS);
    let bytes = std::fs::read(&file).unwrap();
    assert!(bytes.starts_with(b"OAPN\x01") && !bytes.windows(9).any(|w| w == b"fictional"));
    // Simulate a crash with a partial temporary file before rename.
    write_private(&file.with_file_name(".pool.accounts.123.1.tmp"), &bytes[..bytes.len() / 2]).unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", &format!("store::ownership_tests::{name}")])
        .env("POOL_TEST_CASE", "reopen").status().unwrap();
    assert!(status.success());
}

#[test]
#[ignore = "live: mismatched native files and parked sign-ins in a private pool"]
fn a_mixed_or_shared_sign_in_never_enters_the_native_store() {
    if std::env::var_os("POOL_TEST_CASE").is_none() {
        return isolated("native_tests::a_mixed_or_shared_sign_in_never_enters_the_native_store", "default");
    }
    let pool = pool();
    let before = ownership_bytes();
    for (field, wrong) in [
        ("/tokens/account_id", "another workspace"), ("/tokens/login_owner_id","other owner"),
        ("/tokens/oauth_provenance/client_id", "other client"), ("/OPENAI_API_KEY", "fictional key"),
    ] {
        let mut file = codex();
        *file.pointer_mut(field).unwrap() = wrong.into();
        assert_eq!(SAM.save(&pool, "sam", None, file, None), Err(Failure::Invalid));
    }
    let mut file = codex();
    file["accounts"] = json!([{},{}]);
    assert_eq!(SAM.save(&pool, "sam", None, file, None), Err(Failure::Invalid));
    let mut file = codex();
    file["tokens"]["refresh_token"] = "fictional parked refresh".into();
    assert_eq!(SAM.save(&pool, "sam", None, file, None), Err(Failure::SharedRefresh));
    for field in ["accountUuid","organizationUuid","emailAddress"] {
        let (auth, mut profile) = claude();
        profile["oauthAccount"][field] = "other".into();
        assert_eq!(ANA.save(&pool, "ana", None, auth, Some(profile)), Err(Failure::Invalid));
    }
    let mut file = agy();
    file["auth_method"] = "other".into();
    assert_eq!(KIM.save(&pool, "kim", None, file, None), Err(Failure::Invalid));
    assert!(ownership_bytes() == before);

    KIM.save(&pool, "kim", None, agy(), None).unwrap();
    let standby = Target { id: "0000000000000004", ..KIM };
    assert_eq!(standby.save(&pool, "duplicate", None, agy(), None), Err(Failure::Duplicate));
    let mut other = agy();
    other["id_token_email"] = "ana@example.invalid".into();
    assert_eq!(standby.save(&pool, "other", None, other, None), Err(Failure::SharedRefresh));

    // The same person can have a separate sign-in for another organization.
    let (mut auth, mut profile) = claude();
    ANA.save(&pool, "ana", None, auth.clone(), Some(profile.clone())).unwrap();
    auth["claudeAiOauth"]["organizationUuid"] = "lab".into();
    auth["claudeAiOauth"]["refreshToken"] = "fictional lab refresh".into();
    profile["oauthAccount"]["organizationUuid"] = "lab".into();
    profile["knownAccounts"]["ana"]["organizations"]["lab"] = json!({"organizationName":"Lab"});
    let original = ANA.read(&pool).unwrap();
    assert_eq!(ANA.save(&pool, "replace", Some(&original), auth.clone(), Some(profile.clone())), Err(Failure::Invalid));
    let lab = Target { id: "0000000000000005", ..ANA };
    assert_eq!(lab.save(&pool, "lab", None, auth, Some(profile)), Ok(1));
    assert!(ownership_bytes()["programs"]["claude"]["native"]["active"] == ANA.id);
    assert!(ANA.read(&pool).unwrap() == original);
}

#[test]
#[ignore = "live: stale and repeated native saves against an isolated store"]
fn a_late_save_cannot_replay_an_older_native_sign_in() {
    if std::env::var_os("POOL_TEST_CASE").is_none() {
        return isolated("native_tests::a_late_save_cannot_replay_an_older_native_sign_in", "default");
    }
    let pool = pool();
    SAM.save(&pool, "sam", None, codex(), None).unwrap();
    let original = SAM.read(&pool).unwrap();
    let mut next = codex();
    next["tokens"]["refresh_token"] = "fictional renewed".into();
    let save = || SAM.save(&pool, "renew", Some(&original), next.clone(), None);
    assert_eq!(save(), Ok(2));
    assert_eq!(save(), Ok(2));
    assert_eq!(SAM.save(&pool, "late", Some(&original), codex(), None), Err(Failure::Stale));
    let mut current = SAM.read(&pool).unwrap();
    let stale = Target { generation: 2, ..SAM };
    assert_eq!(stale.save(&pool, "wrong-generation", Some(&current), codex(), None), Err(Failure::Stale));
    current.auth = codex();
    assert_eq!(SAM.save(&pool, "wrong-prior", Some(&current), codex(), None), Err(Failure::Stale));
    let kept = SAM.read(&pool).unwrap();
    assert!(kept.auth == next && kept.revision == 2);
}
