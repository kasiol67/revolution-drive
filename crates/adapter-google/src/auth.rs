use std::time::Duration;

use oauth2::basic::BasicClient;
use oauth2::{
    AuthUrl, AuthorizationCode, ClientId, ClientSecret, CsrfToken, EndpointNotSet, EndpointSet,
    PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, Scope, TokenResponse, TokenUrl,
};
use revolution_drive_application::ports::{
    AccessGrant, AccessToken, Authenticator, AuthorizedTokens, PendingAuthorization, PortError,
    RefreshToken,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
#[cfg(test)]
use url::Url;

use crate::ClientConfig;

const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
/// Full Drive access, needed to sync files in both directions.
const DRIVE_SCOPE: &str = "https://www.googleapis.com/auth/drive";
/// How long to wait for the user to finish signing in.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const DEFAULT_TOKEN_LIFETIME: Duration = Duration::from_secs(60 * 60);

type OAuthClient =
    BasicClient<EndpointSet, EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointSet>;

/// Page shown in the browser after sign-in, so the user knows to return to the app.
/// Front-ends provide it already translated.
#[derive(Clone)]
pub struct CallbackPage {
    pub success: String,
    pub failure: String,
}

/// OAuth 2.0 for installed apps: authorization code with PKCE, received on a
/// loopback HTTP server.
/// See <https://developers.google.com/identity/protocols/oauth2/native-app>.
pub struct GoogleAuthenticator {
    client: OAuthClient,
    http: oauth2::reqwest::Client,
    page: CallbackPage,
}

pub struct GooglePendingAuthorization {
    url: String,
    listener: TcpListener,
    redirect: RedirectUrl,
    csrf: CsrfToken,
    verifier: PkceCodeVerifier,
}

impl PendingAuthorization for GooglePendingAuthorization {
    fn url(&self) -> &str {
        &self.url
    }
}

impl GoogleAuthenticator {
    pub fn new(config: ClientConfig, http: oauth2::reqwest::Client, page: CallbackPage) -> Self {
        let client = BasicClient::new(ClientId::new(config.client_id))
            .set_client_secret(ClientSecret::new(config.client_secret))
            .set_auth_uri(AuthUrl::new(AUTH_URL.to_owned()).expect("valid URL"))
            .set_token_uri(TokenUrl::new(TOKEN_URL.to_owned()).expect("valid URL"));
        Self { client, http, page }
    }
}

impl Authenticator for GoogleAuthenticator {
    type Pending = GooglePendingAuthorization;

    async fn start(&self) -> Result<GooglePendingAuthorization, PortError> {
        // Port 0: the OS picks a free port; Google accepts any loopback port.
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(PortError::new)?;
        let port = listener.local_addr().map_err(PortError::new)?.port();
        let redirect =
            RedirectUrl::new(format!("http://127.0.0.1:{port}")).map_err(PortError::new)?;
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let (url, csrf) = self
            .client
            .clone()
            .set_redirect_uri(redirect.clone())
            .authorize_url(CsrfToken::new_random)
            .add_scope(Scope::new(DRIVE_SCOPE.to_owned()))
            .set_pkce_challenge(challenge)
            // Without these, Google only returns a refresh token on first consent.
            .add_extra_param("access_type", "offline")
            .add_extra_param("prompt", "consent")
            .url();
        Ok(GooglePendingAuthorization {
            url: url.into(),
            listener,
            redirect,
            csrf,
            verifier,
        })
    }

    async fn finish(
        &self,
        pending: GooglePendingAuthorization,
    ) -> Result<AuthorizedTokens, PortError> {
        let code = tokio::time::timeout(SIGN_IN_TIMEOUT, self.receive_code(&pending))
            .await
            .map_err(|_| PortError::new("timed out waiting for sign-in"))??;
        drop(pending.listener);
        let response = self
            .client
            .clone()
            .set_redirect_uri(pending.redirect)
            .exchange_code(code)
            .set_pkce_verifier(pending.verifier)
            .request_async(&self.http)
            .await
            .map_err(|_| PortError::new("token exchange failed"))?;
        if response.access_token().secret().trim().is_empty()
            || response.expires_in().is_some_and(|s| s.is_zero())
            || !matches!(response.token_type(), oauth2::basic::BasicTokenType::Bearer)
        {
            return Err(PortError::new("auth.invalid_response"));
        }
        let refresh = response
            .refresh_token()
            .filter(|t| !t.secret().trim().is_empty())
            .ok_or_else(|| PortError::new("Google did not return a refresh token"))?;
        Ok(AuthorizedTokens {
            access: AccessToken::new(response.access_token().secret()),
            refresh: RefreshToken::new(refresh.secret()),
        })
    }

    async fn refresh(&self, token: &RefreshToken) -> Result<AccessGrant, PortError> {
        let response = self
            .client
            .exchange_refresh_token(&oauth2::RefreshToken::new(token.secret().to_owned()))
            .request_async(&self.http)
            .await
            .map_err(|error| {
                use oauth2::basic::BasicErrorResponseType::{
                    InvalidClient, InvalidGrant, UnauthorizedClient,
                };
                match error {
                    oauth2::RequestTokenError::ServerResponse(e)
                        if matches!(
                            e.error(),
                            InvalidGrant | InvalidClient | UnauthorizedClient
                        ) =>
                    {
                        PortError::revoked()
                    }
                    _ => PortError::new("auth.refresh_failed"),
                }
            })?;
        if !matches!(response.token_type(), oauth2::basic::BasicTokenType::Bearer)
            || response
                .refresh_token()
                .is_some_and(|r| r.secret().trim().is_empty())
        {
            return Err(PortError::new("auth.invalid_response"));
        }
        Ok(AccessGrant {
            rotated: response
                .refresh_token()
                .map(|t| RefreshToken::new(t.secret())),
            token: AccessToken::new(response.access_token().secret()),
            // Google access tokens last one hour; it always sends `expires_in`.
            expires_in: response.expires_in().unwrap_or(DEFAULT_TOKEN_LIFETIME),
        })
    }
}

impl GoogleAuthenticator {
    /// Serves the loopback redirect until Google calls it with a code or an error.
    async fn receive_code(
        &self,
        pending: &GooglePendingAuthorization,
    ) -> Result<AuthorizationCode, PortError> {
        loop {
            let (mut stream, _) = pending.listener.accept().await.map_err(PortError::new)?;
            let Ok(Some(query)) =
                tokio::time::timeout(Duration::from_secs(3), read_request_query(&mut stream)).await
            else {
                // Not the redirect (e.g. a favicon request).
                respond(&mut stream, "404 Not Found", "").await;
                continue;
            };
            let result = parse_redirect(&query, pending.csrf.secret());
            let (status, message) = match &result {
                Ok(_) => ("200 OK", &self.page.success),
                Err(_) => ("400 Bad Request", &self.page.failure),
            };
            respond(&mut stream, status, &html_page(message)).await;
            return result;
        }
    }
}

/// Returns the query string of an HTTP `GET /?...` request.
async fn read_request_query(stream: &mut TcpStream) -> Option<String> {
    let host = stream.local_addr().ok()?.to_string();
    let mut input = BufReader::new(stream.take(16384));
    let mut line = String::new();
    input.read_line(&mut line).await.ok()?;
    let mut parts = line.trim_end().split(' ');
    if parts.next() != Some("GET") {
        return None;
    }
    let query = parts.next()?.strip_prefix("/?")?.to_owned();
    if !matches!(parts.next(), Some("HTTP/1.1" | "HTTP/1.0")) || parts.next().is_some() {
        return None;
    }
    let mut seen = false;
    loop {
        line.clear();
        if input.read_line(&mut line).await.ok()? == 0 {
            return None;
        }
        if line == "\r\n" {
            return seen.then_some(query);
        }
        let (name, value) = line.split_once(':')?;
        if name.eq_ignore_ascii_case("host") {
            if seen || value.trim() != host {
                return None;
            }
            seen = true;
        }
    }
}

fn parse_redirect(query: &str, expected_state: &str) -> Result<AuthorizationCode, PortError> {
    let invalid = || PortError::new("auth.invalid_callback");
    let mut state = None;
    let mut code = None;
    let mut denied = false;
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match name.as_ref() {
            "state" if state.is_none() => state = Some(value),
            "code" if code.is_none() => code = Some(value),
            "error" if !denied => denied = true,
            "state" | "code" | "error" => return Err(invalid()),
            _ => {}
        }
    }
    if state.as_deref() != Some(expected_state) || denied || query.contains('#') {
        return Err(invalid());
    }
    code.filter(|s| !s.trim().is_empty() && s.bytes().all(|b| b.is_ascii_graphic()))
        .map(|s| AuthorizationCode::new(s.into_owned()))
        .ok_or_else(invalid)
}

async fn respond(stream: &mut TcpStream, status: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    // The browser may have gone away; the sign-in result is what matters.
    let _ = stream.write_all(response.as_bytes()).await;
}

fn html_page(message: &str) -> String {
    let message = message
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Revolution Drive</title></head>\
         <body style=\"font-family:sans-serif;text-align:center;margin-top:4em\"><h1>Revolution Drive</h1><p>{message}</p></body></html>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_code_with_matching_state() {
        let code = parse_redirect("state=abc&code=4%2F0xyz&scope=drive", "abc").unwrap();
        assert_eq!(code.secret(), "4/0xyz");
    }

    #[test]
    fn rejects_wrong_state_and_errors() {
        assert!(parse_redirect("state=evil&code=x", "abc").is_err());
        assert!(parse_redirect("error=access_denied&state=abc", "abc").is_err());
        assert!(parse_redirect("state=abc", "abc").is_err());
    }

    #[test]
    fn page_escapes_message() {
        assert!(html_page("<b>&").contains("&lt;b&gt;&amp;"));
    }

    #[tokio::test]
    async fn loopback_receives_code_and_ignores_other_requests() {
        let auth = GoogleAuthenticator::new(
            ClientConfig {
                client_id: format!("synthetic-{}", std::process::id()),
                client_secret: format!("inert-{}", std::process::id()),
            },
            crate::http_client(),
            CallbackPage {
                success: "ok".into(),
                failure: "failed".into(),
            },
        );
        let pending = auth.start().await.unwrap();
        let url = Url::parse(pending.url()).unwrap();
        let param = |name| {
            url.query_pairs()
                .find(|(k, _)| k == name)
                .unwrap()
                .1
                .into_owned()
        };
        assert_eq!(param("scope"), DRIVE_SCOPE);
        assert_eq!(param("code_challenge_method"), "S256");
        let (redirect, state) = (param("redirect_uri"), param("state"));

        let browser = tokio::spawn(async move {
            let http = oauth2::reqwest::Client::new();
            let favicon = http
                .get(format!("{redirect}/favicon.ico"))
                .send()
                .await
                .unwrap();
            assert_eq!(favicon.status(), 404);
            let page = http
                .get(format!("{redirect}/?state={state}&code=the-code"))
                .send()
                .await
                .unwrap();
            assert_eq!(page.status(), 200);
            assert!(page.text().await.unwrap().contains("ok"));
        });

        let code = auth.receive_code(&pending).await.unwrap();
        browser.await.unwrap();
        assert_eq!(code.secret(), "the-code");
    }

    fn test_auth(socket: &TcpListener) -> GoogleAuthenticator {
        let mut auth = GoogleAuthenticator::new(
            ClientConfig::manual(
                format!("id-{}", std::process::id()),
                format!("secret-{}", std::process::id()),
            )
            .unwrap(),
            crate::http_client(),
            CallbackPage {
                success: "ok".into(),
                failure: "error".into(),
            },
        );
        auth.client = auth.client.set_token_uri(
            TokenUrl::new(format!("http://{}/token", socket.local_addr().unwrap())).unwrap(),
        );
        auth
    }

    async fn exchange(
        socket: &TcpListener,
        response: &str,
        status: &str,
    ) -> std::collections::HashMap<String, String> {
        let (conn, _) = socket.accept().await.unwrap();
        let mut stream = BufReader::new(conn);
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("POST /token "));
        let mut length = 0usize;
        loop {
            line.clear();
            assert!(stream.read_line(&mut line).await.unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some((key, value)) = line.split_once(':')
                && key.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap();
            }
        }
        let mut data = vec![0; length];
        stream.read_exact(&mut data).await.unwrap();
        stream.get_mut().write_all(format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{response}",response.len()).as_bytes()).await.unwrap();
        url::form_urlencoded::parse(&data).into_owned().collect()
    }

    #[tokio::test]
    async fn fake_browser_exchange_checks_pkce_and_consumes_callback_once() {
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let auth = test_auth(&socket);
        let marker = format!("inert-{}", std::process::id());
        for valid in [true, false] {
            let pending = auth.start().await.unwrap();
            let url = Url::parse(pending.url()).unwrap();
            let params: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
            let target = format!(
                "{}/?state={}&code={marker}",
                params["redirect_uri"], params["state"]
            );
            let response = if valid {
                serde_json::json!({"access_token":marker,"refresh_token":marker,"expires_in":3600,"token_type":"Bearer"}).to_string()
            } else {
                marker.clone()
            };
            let browser = async {
                assert!(
                    oauth2::reqwest::get(&target)
                        .await
                        .unwrap()
                        .status()
                        .is_success()
                );
            };
            let (result, form, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(
                    auth.finish(pending),
                    exchange(&socket, &response, "200 OK"),
                    browser
                )
            })
            .await
            .unwrap();
            assert!(form["code"] == marker);
            assert!(form["redirect_uri"] == params["redirect_uri"]);
            assert!(
                PkceCodeChallenge::from_code_verifier_sha256(&PkceCodeVerifier::new(
                    form["code_verifier"].clone()
                ))
                .as_str()
                    == params["code_challenge"]
            );
            if valid {
                assert!(result.unwrap().refresh.secret() == marker);
            } else {
                let err = result.unwrap_err();
                assert!(!format!("{err:?} {err}").contains(&marker));
            }
            assert!(oauth2::reqwest::get(&target).await.is_err());
        }
        for suffix in [
            "error=access_denied",
            "code=x&code=y",
            "code=x&state=y",
            "code=",
            "error=denied&code=x",
        ] {
            let pending = auth.start().await.unwrap();
            let target = format!(
                "{}/?state={}&{suffix}",
                pending.redirect.as_str().trim_end_matches('/'),
                pending.csrf.secret()
            );
            let (result, browser) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(auth.finish(pending), oauth2::reqwest::get(target))
            })
            .await
            .unwrap();
            assert!(result.is_err());
            assert!(browser.unwrap().status().is_client_error());
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(10), socket.accept())
                .await
                .is_err()
        );
    }
    #[tokio::test]
    async fn refresh_distinguishes_revocation_from_network_loss() {
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let auth = test_auth(&socket);
        let token = RefreshToken::new(format!("synthetic-{}", std::process::id()));
        let body = serde_json::json!({"error":"invalid_grant","error_description":token.secret()})
            .to_string();
        let (result, form) = tokio::join!(
            auth.refresh(&token),
            exchange(&socket, &body, "400 Bad Request")
        );
        assert!(form["refresh_token"] == token.secret());
        let err = result.unwrap_err();
        assert!(err.is_revoked());
        assert!(!format!("{err} {err:?}").contains(token.secret()));
        drop(socket);
        assert!(!auth.refresh(&token).await.unwrap_err().is_revoked());
    }
}
