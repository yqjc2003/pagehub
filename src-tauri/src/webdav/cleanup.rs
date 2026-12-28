use super::{client, network_error, read_record, remote_directory, Config};
use crate::sync_cleanup::{obsolete, LIMIT};
use quick_xml::{events::Event, Reader};
use url::Url;

#[derive(Default)]
struct Entry {
    href: String,
    modified: i64,
    regular: bool,
    collection: bool,
}

fn candidates(bytes: &[u8], dir: &Url, current: &str) -> Result<Vec<Url>, String> {
    let mut xml = Reader::from_reader(bytes);
    let mut field = String::new();
    let mut row = Entry::default();
    let mut result = Vec::new();
    loop {
        match xml.read_event().map_err(|e| e.to_string())? {
            Event::Start(tag) | Event::Empty(tag) => {
                field = tag.local_name().as_ref().to_owned();
                match field.as_str() {
                    "response" => row = Entry::default(),
                    "resourcetype" => row.regular = true,
                    "collection" => row.collection = true,
                    _ => {}
                }
            }
            Event::Text(text) => {
                let value = text.as_ref();
                match field.as_str() {
                    "href" => row.href = value.trim().into(),
                    "getlastmodified" => row.modified = parse_time(value.trim()),
                    _ => {}
                }
            }
            Event::End(tag) => {
                field.clear();
                if tag.local_name().as_ref() != "response" || !row.regular || row.collection {
                    continue;
                }
                let Ok(url) = dir.join(&row.href) else {
                    continue;
                };
                let Some(name) = url.path().rsplit('/').next() else {
                    continue;
                };
                if obsolete(name, current, row.modified)
                    && dir.join(name).ok().as_ref() == Some(&url)
                {
                    result.push(url);
                    if result.len() == LIMIT {
                        break;
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(result)
}

fn parse_time(s: &str) -> i64 {
    chrono::DateTime::parse_from_rfc2822(s).map_or(0, |d| d.timestamp())
}

pub(super) async fn sweep(config: &Config, current: &str) -> Result<(), String> {
    let client = client(config)?;
    let dir = remote_directory(&config.url)?;
    let auth = |r: reqwest::RequestBuilder| r.basic_auth(&config.username, Some(&config.password));
    let method = reqwest::Method::from_bytes(b"PROPFIND").unwrap();
    let mut response=auth(client.request(method,dir.clone())).header("Depth","1")
        .header("Content-Type","application/xml")
        .body(r#"<d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:getlastmodified/></d:prop></d:propfind>"#)
        .send().await.and_then(|r|r.error_for_status()).map_err(network_error)?;
    let mut bytes = Vec::new();
    while let Some(part) = response.chunk().await.map_err(network_error)? {
        if bytes.len() + part.len() > 8 * 1024 * 1024 {
            return Ok(());
        }
        bytes.extend_from_slice(&part);
    }
    for url in candidates(&bytes, &dir, current)? {
        let head = auth(client.head(url.clone()))
            .send()
            .await
            .map_err(network_error)?;
        let Some(tag) = head
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .filter(|s| s.starts_with('"') && s.ends_with('"'))
        else {
            continue;
        };
        let modified = head
            .headers()
            .get("last-modified")
            .and_then(|v| v.to_str().ok())
            .map_or(0, parse_time);
        if !head.status().is_success()
            || !crate::sync_cleanup::stale(modified, chrono::Utc::now().timestamp())
        {
            continue;
        }
        let Some((clock, _)) = read_record(&client, config, &dir).await? else {
            break;
        };
        if clock["version"] != 2
            || clock["database_sha256"] != current
            || clock.get("checkpoint_pending").is_some()
        {
            break;
        }
        let db = dir.join("pagehub.db").map_err(|e| e.to_string())?;
        if !super::bound(&client, config, &db, &clock).await {
            break;
        }
        auth(client.delete(url))
            .header("If-Match", tag)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(network_error)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_delete_with_strong_etag_and_current_checkpoint() {
        use axum::{
            http::{HeaderMap, Method, StatusCode, Uri},
            response::IntoResponse,
            routing::any,
            Router,
        };
        use std::sync::{Arc, Mutex};
        tauri::async_runtime::block_on(async {
            let old = crate::sync_delta::name(&"1".repeat(64)).unwrap();
            let current = "2".repeat(64);
            let body=format!("<multistatus><response><href>{old}</href><resourcetype/><getlastmodified>Wed, 21 Oct 2015 07:28:00 GMT</getlastmodified></response></multistatus>");
            let clock=serde_json::json!({"version":2,"database_sha256":current,"etag":"\"db\"","database_size":4}).to_string();
            let deleted = Arc::new(Mutex::new(Vec::new()));
            let sink = deleted.clone();
            let handler = move |method: Method, uri: Uri, headers: HeaderMap| {
                let body = body.clone();
                let clock = clock.clone();
                let sink = sink.clone();
                async move {
                    let name = uri.path().rsplit('/').next().unwrap();
                    match (method.as_str(), name) {
                        ("PROPFIND", "") => body.into_response(),
                        ("GET", "pagehub.sync.json") => clock.into_response(),
                        ("HEAD", "pagehub.db") => {
                            ([("etag", "\"db\""), ("content-length", "4")], "data").into_response()
                        }
                        ("HEAD", _) => (
                            [
                                ("etag", "\"delta\""),
                                ("last-modified", "Wed, 21 Oct 2015 07:28:00 GMT"),
                            ],
                            "x",
                        )
                            .into_response(),
                        ("DELETE", _) => {
                            assert_eq!(headers["if-match"], "\"delta\"");
                            sink.lock().unwrap().push(name.to_string());
                            StatusCode::NO_CONTENT.into_response()
                        }
                        _ => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            };
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let config = Config {
                url: format!("http://{}/", listener.local_addr().unwrap()),
                username: "u".into(),
                password: "p".into(),
                mode: "push".into(),
                allow_invalid_cert: false,
            };
            let server = tokio::spawn(async move {
                axum::serve(listener, Router::new().fallback(any(handler)))
                    .await
                    .unwrap()
            });
            sweep(&config, &"9".repeat(64)).await.unwrap();
            assert!(deleted.lock().unwrap().is_empty());
            sweep(&config, &current).await.unwrap();
            assert_eq!(*deleted.lock().unwrap(), vec![old]);
            server.abort();
        });
    }

    #[test]
    fn dav_cleanup_only_selects_stale_sibling_files() {
        let dir = Url::parse("https://example.org/app/pagehub/").unwrap();
        let old = crate::sync_delta::name(&"1".repeat(64)).unwrap();
        let current = "2".repeat(64);
        let mut xml = String::from("<d:multistatus xmlns:d='DAV:'>");
        for (path, kind) in [
            (old.clone(), ""),
            (format!("../{old}"), ""),
            (format!("https://other.org/app/pagehub/{old}"), ""),
            (crate::sync_delta::name(&current).unwrap(), ""),
            (old.clone(), "<d:collection/>"),
            ("pagehub.db".into(), ""),
        ] {
            xml+=&format!("<d:response><d:href>{path}</d:href><d:propstat><d:prop><d:resourcetype>{kind}</d:resourcetype><d:getlastmodified>Wed, 21 Oct 2015 07:28:00 GMT</d:getlastmodified></d:prop></d:propstat></d:response>");
        }
        xml += "</d:multistatus>";
        assert_eq!(
            candidates(xml.as_bytes(), &dir, &current).unwrap(),
            vec![dir.join(&old).unwrap()]
        );
    }
}
