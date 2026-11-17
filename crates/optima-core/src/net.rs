//! Optima.Core.Net (HttpPool.cs): the one HTTP agent behind every outbound call Optima makes, so
//! the app has one connection pool, one TLS setup and decompression everywhere. The calls are
//! blocking: the app makes them on worker threads, never on the UI thread.

use std::io;
use std::sync::OnceLock;
use std::time::Duration;

use ureq::http::{Request, Response};
use ureq::{Agent, Body};

/// "Optima/x.y.z", the User-Agent every call carries.
pub fn user_agent() -> String {
    format!("Optima/{}", crate::updates::current_version().three())
}

/// How a request leaves the app: the shared agent in production, a fake in tests.
pub trait Transport: Send + Sync {
    /// Sends the request; a non-empty body is sent with it. Any status is a response, a 4xx or 5xx
    /// included. `timeout` covers the whole call, reading the body included.
    fn send(&self, request: Request<Vec<u8>>, timeout: Duration) -> Result<Response<Body>, ureq::Error>;
}

/// The app-wide agent: connect timeout 10 s, gzip and brotli, the Optima User-Agent.
pub fn shared() -> &'static Agent {
    static AGENT: OnceLock<Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        Agent::new_with_config(
            Agent::config_builder()
                .http_status_as_error(false)
                .timeout_connect(Some(Duration::from_secs(10)))
                .user_agent(user_agent())
                // Trust what Windows trusts, as .NET did: networks that inspect HTTPS add their root there.
                .tls_config(ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
                .build(),
        )
    })
}

impl Transport for Agent {
    fn send(&self, request: Request<Vec<u8>>, timeout: Duration) -> Result<Response<Body>, ureq::Error> {
        let (parts, body) = request.into_parts();
        // An empty body is sent as none, so a GET carries no Content-Length.
        if body.is_empty() {
            let request = self.configure_request(Request::from_parts(parts, ())).timeout_global(Some(timeout)).build();
            self.run(request)
        } else {
            let request = self.configure_request(Request::from_parts(parts, body)).timeout_global(Some(timeout)).build();
            self.run(request)
        }
    }
}

/// Whether the time ran out, which callers word differently from nothing answering.
pub fn is_timeout(error: &ureq::Error) -> bool {
    match error {
        ureq::Error::Timeout(_) => true,
        ureq::Error::Io(e) => e.kind() == io::ErrorKind::TimedOut,
        _ => false,
    }
}

/// A GET for `url`, or none when it is not a valid address.
pub fn get(url: &str) -> Option<Request<Vec<u8>>> {
    Request::get(url).body(Vec::new()).ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;

    type Responder = Box<dyn Fn(&Request<Vec<u8>>) -> Result<(u16, String), ureq::Error> + Send + Sync>;

    /// Answers every request from a callback and remembers what was asked (FakeHandler).
    pub struct Fake {
        respond: Responder,
        /// Each request's URL and body, in order.
        pub requests: Mutex<Vec<(String, String)>>,
    }

    impl Fake {
        pub fn new(respond: impl Fn(&Request<Vec<u8>>) -> Result<(u16, String), ureq::Error> + Send + Sync + 'static) -> Self {
            Self { respond: Box::new(respond), requests: Mutex::default() }
        }

        /// The same answer to everything.
        pub fn answering(status: u16, body: &str) -> Self {
            let body = body.to_string();
            Self::new(move |_| Ok((status, body.clone())))
        }

        pub fn always_throws() -> Self {
            Self::new(|_| Err(ureq::Error::Io(io::Error::other("simulated network outage"))))
        }

        pub fn last_url(&self) -> Option<String> {
            self.requests.lock().unwrap().last().map(|(url, _)| url.clone())
        }

        pub fn last_body(&self) -> Option<String> {
            self.requests.lock().unwrap().last().map(|(_, body)| body.clone())
        }

        pub fn urls(&self) -> Vec<String> {
            self.requests.lock().unwrap().iter().map(|(url, _)| url.clone()).collect()
        }
    }

    impl Transport for Fake {
        fn send(&self, request: Request<Vec<u8>>, _timeout: Duration) -> Result<Response<Body>, ureq::Error> {
            let body = String::from_utf8_lossy(request.body()).into_owned();
            self.requests.lock().unwrap().push((request.uri().to_string(), body));
            let (status, text) = (self.respond)(&request)?;
            Ok(Response::builder().status(status).body(Body::builder().data(text)).unwrap())
        }
    }

    /// Network: `cargo test -p optima-core -- --ignored real_https`.
    #[test]
    #[ignore]
    fn real_https_through_the_windows_certificate_store() {
        let response = shared().get(crate::updates::LATEST_RELEASE_URL).call().unwrap();
        assert!(response.status().as_u16() < 500);
    }

    #[test]
    fn the_user_agent_names_this_build() {
        assert_eq!(user_agent(), format!("Optima/{}", env!("CARGO_PKG_VERSION")));
        assert!(get("not a url").is_none());
        assert!(is_timeout(&ureq::Error::Io(io::Error::from(io::ErrorKind::TimedOut))));
        assert!(!is_timeout(&ureq::Error::Io(io::Error::other("refused"))));
    }
}
