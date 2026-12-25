use crate::config::{Feishu, Instance, secret};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, KeyInit, Mac};
use jiff::Timestamp;
use reqwest::Client;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn mac(key: &[u8], content: &str) -> Vec<u8> {
    let mut h = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    h.update(content.as_bytes());
    h.finalize().into_bytes().to_vec()
}
fn hex(input: &[u8]) -> String {
    const DIGITS: &[u8] = b"0123456789abcdef";
    let mut text = String::with_capacity(input.len() * 2);
    for &b in input {
        text.push(DIGITS[usize::from(b >> 4)] as char);
        text.push(DIGITS[usize::from(b & 15)] as char);
    }
    text
}
pub fn hash(s: &[u8]) -> String {
    hex(&Sha256::digest(s))
}
pub(crate) async fn response(mut r: reqwest::Response) -> Result<Value> {
    ensure!(r.status().is_success(), "HTTP {}", r.status());
    let mut data = Vec::new();
    while let Some(b) = r
        .chunk()
        .await
        .map_err(|_| anyhow::anyhow!("read failed"))?
    {
        ensure!(data.len() + b.len() <= 4 * 1024 * 1024, "oversize response");
        data.extend_from_slice(&b);
    }
    serde_json::from_slice(&data).context("bad response")
}
pub async fn page(
    client: &Client,
    i: &Instance,
    start: i64,
    end: i64,
    offset: usize,
    limit: usize,
) -> Result<Value> {
    let body=json!({"InstanceId":i.instance_id,"StartTime":start,"EndTime":end,"SortBy":"Timestamp","OrderBy":"ASC","Offset":offset,"Limit":limit}).to_string();
    request(client, i, "cdb", "DescribeSlowLogData", "2017-03-20", body).await
}
pub async fn request(
    client: &Client,
    i: &Instance,
    service: &str,
    action: &str,
    version: &str,
    body: String,
) -> Result<Value> {
    let now = Timestamp::now();
    let ts = now.as_second();
    let date = now.strftime("%Y-%m-%d").to_string();
    let scope = format!("{date}/{service}/tc3_request");
    let host = format!("{service}.tencentcloudapi.com");
    let headers = "content-type;host";
    let canonical = format!(
        "POST\n/\n\ncontent-type:application/json\nhost:{host}\n\n{headers}\n{}",
        hash(body.as_bytes())
    );
    let sign = format!(
        "TC3-HMAC-SHA256\n{ts}\n{scope}\n{}",
        hash(canonical.as_bytes())
    );
    let (id, key, token) = i.cloud_keys();
    let k = mac(format!("TC3{}", secret(key)?).as_bytes(), &date);
    let k = mac(&mac(&k, service), "tc3_request");
    let sig = hex(&mac(&k, &sign));
    let auth = format!(
        "TC3-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={headers}, Signature={sig}",
        secret(id)?
    );
    let mut req = client
        .post(format!("https://{host}/"))
        .header("Authorization", auth)
        .header("Content-Type", "application/json")
        .header("X-TC-Action", action)
        .header("X-TC-Version", version)
        .header("X-TC-Timestamp", ts)
        .header("X-TC-Region", i.region.as_deref().context("region")?)
        .body(body);
    if let Some(token) = token.and_then(|k| secret(k).ok()) {
        req = req.header("X-TC-Token", token);
    }
    let mut v = response(
        req.send()
            .await
            .map_err(|_| anyhow::anyhow!("cloud request failed"))?,
    )
    .await?;
    let result = v["Response"].take();
    if let Some(e) = result.get("Error") {
        let code = e["Code"].as_str().unwrap_or("");
        if code.starts_with("AuthFailure") || code.starts_with("UnauthorizedOperation") {
            anyhow::bail!("access_denied")
        }
        if code.starts_with("RequestLimitExceeded") {
            anyhow::bail!("rate_limited")
        }
        anyhow::bail!("api_error")
    }
    Ok(result)
}
pub async fn send(client: &Client, c: &Feishu, message: &str) -> Result<()> {
    let url = secret(&c.webhook_env)?;
    ensure!(
        url.starts_with("https://open.feishu.cn/open-apis/bot/v2/hook/"),
        "invalid webhook"
    );
    let ts = Timestamp::now().as_second().to_string();
    let sign = STANDARD.encode(mac(
        format!("{ts}\n{}", secret(&c.secret_env)?).as_bytes(),
        "",
    ));
    let body = json!({"timestamp":ts,"sign":sign,"msg_type":"text","content":{"text":message}});
    post_message(client, &url, &body).await
}

#[derive(Debug)]
pub struct RateLimit(pub i64);
impl std::fmt::Display for RateLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "webhook rate limited for {} seconds", self.0)
    }
}
impl std::error::Error for RateLimit {}

async fn post_message(client: &Client, url: &str, body: &Value) -> Result<()> {
    let reply = client.post(url).json(body).send().await.map_err(|e| {
        if e.is_timeout() {
            anyhow::anyhow!("webhook timeout")
        } else {
            anyhow::anyhow!("webhook unavailable")
        }
    })?;
    if reply.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
        let wait = reply
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(60)
            .clamp(5, 3600);
        return Err(RateLimit(wait).into());
    }
    let result = response(reply).await?;
    ensure!(result["code"] == 0, "webhook delivery rejected");
    Ok(())
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires a loopback listener"]
async fn local_webhook_failures() {
    use axum::{Json, Router, http::StatusCode, routing::post};
    let app = Router::new()
        .route(
            "/limited",
            post(|| async { (StatusCode::TOO_MANY_REQUESTS, [("Retry-After", "120")]) }),
        )
        .route(
            "/slow",
            post(|| async {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }),
        )
        .route("/reject", post(|| async { Json(json!({"code":1})) }))
        .route("/ok", post(|| async { Json(json!({"code":0})) }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let _ = crate::http_client().unwrap();
    let client = Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_millis(500))
        .build()
        .unwrap();
    let request = async |route: &str| {
        post_message(
            &client,
            &format!("http://{addr}/{route}"),
            &json!({"content":{"text":"MW-123"}}),
        )
        .await
    };
    assert_eq!(
        request("limited")
            .await
            .unwrap_err()
            .downcast_ref::<RateLimit>()
            .unwrap()
            .0,
        120
    );
    assert_eq!(
        request("slow").await.unwrap_err().to_string(),
        "webhook timeout"
    );
    assert!(request("reject").await.is_err());
    request("ok").await.unwrap();
    handle.abort();
}
