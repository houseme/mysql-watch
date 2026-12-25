//! Each trust store and client identity belongs to one destination.
use crate::config::{Config, Model};
use anyhow::{Context, Result, ensure};
use rustls::{
    RootCertStore, ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    server::WebPkiClientVerifier,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub cert: PathBuf,
    pub key: PathBuf,
}
impl Identity {
    pub fn resolve(&mut self, base: &Path) -> Result<()> {
        ensure!(
            !self.cert.as_os_str().is_empty() && !self.key.as_os_str().is_empty(),
            "mTLS requires cert and key"
        );
        self.cert = base.join(&self.cert);
        self.key = base.join(&self.key);
        Ok(())
    }
}
fn certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>> {
    let certs = CertificateDer::pem_file_iter(path)?.collect::<Result<Vec<_>, _>>()?;
    ensure!(!certs.is_empty(), "empty certificate chain");
    Ok(certs)
}
fn roots(path: &Path) -> Result<RootCertStore> {
    let mut store = RootCertStore::empty();
    for cert in certificates(path)? {
        store.add(cert)?;
    }
    Ok(store)
}
pub fn server(cert: &Path, key: &Path, client_ca: Option<&Path>) -> Result<ServerConfig> {
    #[expect(deprecated, reason = "use the same provider as SQLx")]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?;
    let builder = if let Some(ca) = client_ca {
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots(ca)?), provider).build()?;
        builder.with_client_cert_verifier(verifier)
    } else {
        builder.with_no_client_auth()
    };
    let mut cfg =
        builder.with_single_cert(certificates(cert)?, PrivateKeyDer::from_pem_file(key)?)?;
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(cfg)
}
pub fn model_client(m: &Model) -> Result<reqwest::Client> {
    let mut builder = crate::http_builder();
    if let Some(ca) = &m.ca {
        roots(ca)?;
        builder = builder.tls_certs_only(reqwest::Certificate::from_pem_bundle(&fs::read(ca)?)?);
    }
    if let Some(id) = &m.mtls {
        let mut pem = fs::read(&id.cert)?;
        pem.push(b'\n');
        pem.extend(fs::read(&id.key)?);
        builder = builder.identity(reqwest::Identity::from_pem(&pem)?);
    }
    Ok(builder.build()?)
}
pub fn check(c: &Config) -> Result<()> {
    if let Some(w) = &c.web
        && let Some((cert, key)) = w.tls_cert.as_ref().zip(w.tls_key.as_ref())
    {
        server(cert, key, w.tls_client_ca.as_deref()).context("invalid Web TLS settings")?;
    }
    let validate = |ca: &Option<PathBuf>, id: &Option<Identity>| -> Result<()> {
        if let Some(ca) = ca {
            roots(ca).context("invalid CA bundle")?;
        }
        if let Some(id) = id {
            #[expect(deprecated, reason = "match SQLx provider")]
            let provider = rustls::crypto::ring::default_provider();
            let pair = rustls::sign::CertifiedKey::from_der(
                certificates(&id.cert)?,
                PrivateKeyDer::from_pem_file(&id.key)?,
                &provider,
            )?;
            pair.keys_match().context("client key mismatch")?;
        }
        Ok(())
    };
    for i in &c.instances {
        if let Some(m) = i.mysql.as_ref().filter(|m| m.enabled) {
            validate(&m.ca, &m.mtls)?;
        }
    }
    if let Some(r) = &c.storage.remote {
        validate(&r.ca, &r.mtls)?;
    }
    if let Some(m) = c.llm.as_ref().filter(|m| m.enabled) {
        validate(&m.ca, &m.mtls)?;
        if m.mtls.is_some() || m.ca.is_some() {
            model_client(m)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_identity_rejected() {
        assert!(toml::from_str::<Identity>("cert='a.pem'").is_err());
        let mut id: Identity = toml::from_str("cert=''\nkey='key.pem'").unwrap();
        assert!(id.resolve(Path::new(".")).is_err());
    }

    #[tokio::test]
    #[ignore = "requires temporary certificates from deploy/verify-tls.sh"]
    async fn local_tls_clients() {
        use axum::{Router, routing::get};
        let dir = PathBuf::from(std::env::var_os("MW_TEST_TLS").unwrap());
        let mut model = Model {
            enabled: true,
            url: String::new(),
            model: "test".into(),
            key_env: "TEST".into(),
            max_requests_per_day: 1,
            ca: Some(dir.join("ca.pem")),
            mtls: None,
        };
        for mutual in [false, true] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let addr = listener.local_addr().unwrap();
            let config = server(
                &dir.join("server.pem"),
                &dir.join("server.key"),
                mutual.then_some(dir.join("ca.pem").as_path()),
            )
            .unwrap();
            let app = Router::new().route("/", get(|| async { "verified" }));
            let tls = axum_server::tls_rustls::RustlsConfig::from_config(Arc::new(config));
            let server = axum_server::tls_rustls::from_tcp_rustls(listener, tls).unwrap();
            let task =
                tokio::spawn(async move { server.serve(app.into_make_service()).await.unwrap() });
            let url = format!("https://{addr}/");
            model.mtls = None;
            let response = model_client(&model).unwrap().get(&url).send().await;
            if mutual {
                assert!(response.is_err());
            } else {
                assert_eq!(response.unwrap().text().await.unwrap(), "verified");
            }
            model.mtls = Some(Identity {
                cert: dir.join("client.pem"),
                key: dir.join("client.key"),
            });
            assert_eq!(
                model_client(&model)
                    .unwrap()
                    .get(&url)
                    .send()
                    .await
                    .unwrap()
                    .text()
                    .await
                    .unwrap(),
                "verified"
            );
            model.mtls = Some(Identity {
                cert: dir.join("alien.pem"),
                key: dir.join("alien.key"),
            });
            if mutual {
                assert!(
                    model_client(&model)
                        .unwrap()
                        .get(&url)
                        .send()
                        .await
                        .is_err()
                );
            }
            task.abort();
        }
    }
}
