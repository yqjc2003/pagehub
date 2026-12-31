use crate::cloud;
use axum::{extract::Query, response::Html, routing::get, Router};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use ring::digest::{digest, SHA256};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::oneshot;
use uuid::Uuid;

// Public identifier for PageHub's personal-account desktop registration. PKCE replaces a client secret.
const PAGEHUB_CLIENT_ID: &str = "797793ce-b7f6-4085-914d-d4f8daeeb94a";
const OAUTH: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0";
const SCOPES: &str = "offline_access https://graph.microsoft.com/Files.ReadWrite.AppFolder";
const REAUTH: &str = "请重新授权 OneDrive";
static CANCEL: Mutex<Option<oneshot::Sender<()>>> = Mutex::new(None);

#[derive(Clone, Serialize, Deserialize)]
pub struct Account {
    pub client_id: String,
    pub root_id: String,
    pub protected: String,
}
#[derive(Serialize, Deserialize)]
struct Tokens {
    access: String,
    refresh: String,
    expires: i64,
}
#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: i64,
}

#[cfg(windows)]
fn crypt(input: &[u8], encrypt: bool) -> Result<Vec<u8>, String> {
    use windows::Win32::{
        Foundation::{LocalFree, HLOCAL},
        Security::Cryptography::{
            CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        },
    };
    let src = CRYPT_INTEGER_BLOB {
        cbData: input.len().try_into().map_err(|_| REAUTH)?,
        pbData: input.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // DPAPI owns the output buffer until LocalFree. No machine-wide or interactive flag.
    unsafe {
        if encrypt {
            CryptProtectData(
                &src,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &src,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        }
        .map_err(|_| "Windows 无法保护或读取 OneDrive 凭据，请重新授权")?;
        if out.pbData.is_null() {
            return Err(REAUTH.into());
        }
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData.cast())));
        Ok(bytes)
    }
}
#[cfg(not(windows))]
fn crypt(_: &[u8], _: bool) -> Result<Vec<u8>, String> {
    Err("OneDrive 凭据保护目前仅支持 Windows".into())
}

impl Tokens {
    fn seal(&self) -> Result<String, String> {
        Ok(B64.encode(crypt(&serde_json::to_vec(self).map_err(|_| REAUTH)?, true)?))
    }
    fn unseal(value: &str) -> Result<Self, String> {
        let bytes = B64.decode(value).map_err(|_| REAUTH)?;
        serde_json::from_slice(&crypt(&bytes, false)?).map_err(|_| REAUTH.into())
    }
}

async fn exchange(
    client: &reqwest::Client,
    client_id: &str,
    params: &[(&str, &str)],
    old: Option<String>,
) -> Result<Tokens, String> {
    let mut form = vec![("client_id", client_id), ("scope", SCOPES)];
    form.extend_from_slice(params);
    let response = client
        .post(format!("{OAUTH}/token"))
        .form(&form)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(super::network)?;
    if !response.status().is_success() {
        let status = response.status();
        let body = response
            .json::<serde_json::Value>()
            .await
            .unwrap_or_default();
        return Err(match body["error"].as_str() {
            Some("invalid_grant") => REAUTH.into(),
            Some("invalid_client" | "unauthorized_client") => {
                "请检查 Entra 应用 ID、个人账号支持和桌面重定向 URI".into()
            }
            _ => format!("微软授权失败（HTTP {status}），请稍后重试"),
        });
    }
    let reply: TokenResponse = response.json().await.map_err(|_| "微软授权响应无效")?;
    if reply.access_token.is_empty() || reply.expires_in <= 0 {
        return Err(REAUTH.into());
    }
    Ok(Tokens {
        access: reply.access_token,
        refresh: reply
            .refresh_token
            .or(old)
            .filter(|v| !v.is_empty())
            .ok_or(REAUTH)?,
        expires: chrono::Utc::now()
            .timestamp()
            .checked_add(reply.expires_in)
            .ok_or(REAUTH)?,
    })
}

pub(super) async fn credentials(
    dir: &Path,
    id: &str,
    client: &reqwest::Client,
) -> Result<(String, String), String> {
    let _lock = cloud::CONFIG_LOCK.lock().await;
    let mut items = cloud::load(dir)?;
    let account = items
        .iter_mut()
        .find(|i| i.id == id)
        .and_then(|i| i.onedrive.as_mut())
        .ok_or(REAUTH)?;
    let mut tokens = Tokens::unseal(&account.protected)?;
    let root = account.root_id.clone();
    if tokens.expires <= chrono::Utc::now().timestamp() + 120 {
        tokens = exchange(
            client,
            &account.client_id,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", &tokens.refresh),
            ],
            Some(tokens.refresh.clone()),
        )
        .await?;
        account.protected = tokens.seal()?;
        cloud::save(dir, &items)?;
    }
    Ok((root, tokens.access))
}

#[tauri::command]
pub fn onedrive_client_id() -> String {
    let runtime = std::env::var("PAGEHUB_ONEDRIVE_CLIENT_ID").ok();
    resolve_client_id(
        runtime.as_deref(),
        option_env!("PAGEHUB_ONEDRIVE_CLIENT_ID"),
    )
}

fn resolve_client_id(runtime: Option<&str>, build: Option<&str>) -> String {
    [runtime, build, Some(PAGEHUB_CLIENT_ID)]
        .into_iter()
        .flatten()
        .filter_map(|s| Uuid::parse_str(s.trim()).ok())
        .find(|id| !id.is_nil())
        .map(|id| id.to_string())
        .unwrap_or_default()
}

fn authorization_url(client_id: &str, redirect: &str, state: &str, verifier: &str) -> url::Url {
    let challenge = B64.encode(digest(&SHA256, verifier.as_bytes()));
    let mut url = url::Url::parse(&format!("{OAUTH}/authorize")).unwrap();
    url.query_pairs_mut().extend_pairs([
        ("client_id", client_id),
        ("response_type", "code"),
        ("redirect_uri", redirect),
        ("response_mode", "query"),
        ("scope", SCOPES),
        ("state", state),
        ("prompt", "select_account"),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
    ]);
    url
}

#[derive(Clone, Copy)]
enum CallbackStatus {
    Received,
    Denied,
    Invalid,
}

impl CallbackStatus {
    fn page(self) -> Html<String> {
        // Only fixed strings and the bundled logo enter the page. Never echo OAuth parameters.
        let (status, heading, message) = match self {
            Self::Received => (
                "received",
                "已收到 OneDrive 授权结果",
                "请返回 PageHub 查看连接状态。",
            ),
            Self::Denied => (
                "denied",
                "未获得 OneDrive 授权",
                "如需连接，请返回 PageHub 重新授权。",
            ),
            Self::Invalid => (
                "invalid",
                "授权请求无效",
                "请返回 PageHub 重新连接 OneDrive。",
            ),
        };
        Html(
            include_str!("callback.html")
                .replace("{{status}}", status)
                .replace("{{heading}}", heading)
                .replace("{{message}}", message)
                .replace("{{logo}}", include_str!("../../../src/assets/pagehub.svg")),
        )
    }
}

async fn browser_code(client_id: &str, verifier: &str) -> Result<(String, String), String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|_| "无法启动本机授权回调")?;
    let redirect = format!(
        "http://localhost:{}",
        listener
            .local_addr()
            .map_err(|_| "无法读取回调端口")?
            .port()
    );
    let state = Uuid::new_v4().to_string();
    let url = authorization_url(client_id, &redirect, &state, verifier);
    let (send, recv) = oneshot::channel();
    let sender = Arc::new(Mutex::new(Some(send)));
    let router = Router::new().route(
        "/",
        get(move |Query(q): Query<HashMap<String, String>>| {
            let state = state.clone();
            let sender = sender.clone();
            async move {
                let status = if q.get("state") != Some(&state) {
                    CallbackStatus::Invalid
                } else {
                    let code = q
                        .get("code")
                        .filter(|c| !c.is_empty() && !q.contains_key("error"))
                        .cloned()
                        .ok_or("微软授权已取消或未获批准");
                    let success = code.is_ok();
                    let sent = sender.lock().unwrap().take().is_some_and(|tx| tx.send(code).is_ok());
                    if !sent {
                        CallbackStatus::Invalid
                    } else if success {
                        CallbackStatus::Received
                    } else {
                        CallbackStatus::Denied
                    }
                };
                (
                    [
                        ("cache-control", "no-store"),
                        ("referrer-policy", "no-referrer"),
                        ("content-security-policy", "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'"),
                    ],
                    status.page(),
                )
            }
        }),
    );
    open::that(url.as_str()).map_err(|_| "无法打开系统浏览器")?;
    let (stop, shutdown) = oneshot::channel::<()>();
    let server = axum::serve(listener, router).with_graceful_shutdown(async move {
        let _ = shutdown.await;
    });
    let mut server = std::pin::pin!(std::future::IntoFuture::into_future(server));
    let code = tokio::select! {
        result=recv=>result.map_err(|_|"授权已中止")?,
        _=&mut server=>return Err("本机授权回调已停止".into()),
    };
    let _ = stop.send(());
    let _ = tokio::time::timeout(Duration::from_secs(1), server).await;
    Ok((code?, redirect))
}

#[tauri::command]
pub fn onedrive_cancel() {
    if let Some(tx) = CANCEL.lock().unwrap().take() {
        let _ = tx.send(());
    }
}

#[tauri::command]
pub async fn onedrive_authorize(
    app: tauri::AppHandle,
    edit: cloud::Edit,
    client_id: String,
) -> Result<(), String> {
    let client_id = Uuid::parse_str(client_id.trim())
        .ok()
        .filter(|u| !u.is_nil())
        .ok_or("请输入有效的 Microsoft Entra 应用（客户端）ID")?
        .to_string();
    let (tx, rx) = oneshot::channel();
    if let Some(old) = CANCEL.lock().unwrap().replace(tx) {
        let _ = old.send(());
    }
    let login = async {
        let verifier = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let (code, redirect) = browser_code(&client_id, &verifier).await?;
        let client = super::client()?;
        let tokens = exchange(
            &client,
            &client_id,
            &[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", &redirect),
                ("code_verifier", &verifier),
            ],
            None,
        )
        .await?;
        let root_id = super::app_root(&client, &tokens.access).await?;
        let account = Account {
            client_id,
            root_id,
            protected: tokens.seal()?,
        };
        cloud::connect_onedrive(&crate::data_dir(&app)?, edit, account).await
    };
    tokio::select! {
        biased;
        _=rx=>Err("已取消 OneDrive 授权".into()),
        result=tokio::time::timeout(Duration::from_secs(300),login)=>result.map_err(|_|"微软登录超时，请重新连接")?,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn callback_pages_have_distinct_outcomes_and_no_external_assets() {
        for (status, heading) in [
            (CallbackStatus::Received, "已收到 OneDrive 授权结果"),
            (CallbackStatus::Denied, "未获得 OneDrive 授权"),
            (CallbackStatus::Invalid, "授权请求无效"),
        ] {
            let html = status.page().0;
            assert!(html.contains(&format!("<h1>{heading}</h1>")));
            assert!(html.contains("关闭此标签页"));
            assert!(html.contains("history.replaceState"));
            assert!(!html.contains("<button"));
            assert!(!html.contains("window.close"));
            assert!(!html.contains("setTimeout"));
            assert!(!html.contains("{{"));
            assert!(!html.contains(" src="));
            assert!(!html.contains(" href="));
        }
    }
    #[test]
    fn desktop_registration_works_without_environment_configuration() {
        let custom = "12345678-1111-2222-3333-0123456789ab";
        assert_eq!(resolve_client_id(None, None), PAGEHUB_CLIENT_ID);
        assert_eq!(resolve_client_id(Some(""), Some(custom)), custom);
        assert_eq!(
            resolve_client_id(Some(custom), Some(PAGEHUB_CLIENT_ID)),
            custom
        );
        assert_eq!(resolve_client_id(Some("invalid"), None), PAGEHUB_CLIENT_ID);
    }
    #[test]
    fn pkce_uses_only_app_folder_and_offline_access() {
        let url = authorization_url(
            PAGEHUB_CLIENT_ID,
            "http://localhost:1234",
            "random",
            "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk",
        );
        let params: HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(url.path(), "/consumers/oauth2/v2.0/authorize");
        assert_eq!(params["client_id"], PAGEHUB_CLIENT_ID);
        assert_eq!(params["redirect_uri"], "http://localhost:1234");
        assert_eq!(params["response_type"], "code");
        assert!(!params.contains_key("client_secret"));
        assert_eq!(
            params["code_challenge"],
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        assert_eq!(params["code_challenge_method"], "S256");
        assert_eq!(params["state"], "random");
        assert_eq!(
            params["scope"],
            "offline_access https://graph.microsoft.com/Files.ReadWrite.AppFolder"
        );
        assert!(!url.as_str().contains("dBjft"));
    }
    #[test]
    #[cfg(windows)]
    fn protects_tokens_on_windows() {
        let tokens = Tokens {
            access: "access-secret".into(),
            refresh: "refresh-secret".into(),
            expires: 90,
        };
        let sealed = tokens.seal().unwrap();
        assert!(!sealed.contains("secret"));
        assert_eq!(Tokens::unseal(&sealed).unwrap().refresh, tokens.refresh);
        assert!(Tokens::unseal("invalid").is_err());
    }
}
