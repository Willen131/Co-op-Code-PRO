use std::sync::LazyLock;
use std::time::Duration;

use reqwest::{Client, Method, RequestBuilder};

use crate::ScmError;

// Only the connection pool is shared. Credentials, request timeouts, rate
// limits and any provider-specific redirect handling stay with each caller.
static POOL: LazyLock<Result<Client, reqwest::Error>> = LazyLock::new(|| {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .pool_max_idle_per_host(8)
        .pool_idle_timeout(Duration::from_secs(60))
        .build()
});

pub(crate) struct ForgeHttp {
    client: Client,
    timeout: Duration,
}

pub(crate) fn safe_resource(value: &str) -> String {
    let path = value.split(['?', '#']).next().unwrap_or_default();
    crate::transport_safe_scm_error_value(path)
}

impl ForgeHttp {
    pub(crate) fn new(forge: &str, timeout: Duration) -> Result<Self, ScmError> {
        let client = POOL.as_ref().map_err(|_| ScmError::Transport {
            forge: forge.into(),
            detail: "HTTP client unavailable".into(),
        })?;
        Ok(Self {
            client: client.clone(),
            timeout,
        })
    }

    pub(crate) fn request(&self, method: Method, url: &str) -> RequestBuilder {
        self.client.request(method, url).timeout(self.timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gitlab::{GitLabAuth, GitLabClient};

    #[tokio::test]
    async fn pooled_connection_keeps_private_tokens_per_request()
    -> Result<(), Box<dyn std::error::Error>> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let peer = tokio::spawn(async move {
            let (socket, _) = listener.accept().await?;
            let mut socket = BufReader::new(socket);
            let mut headers = Vec::new();
            for _ in 0..2 {
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    if socket.read_line(&mut request).await? == 0 {
                        return Err(std::io::ErrorKind::UnexpectedEof.into());
                    }
                }
                headers.push(request.to_ascii_lowercase());
                socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n[]")
                    .await?;
            }
            Ok::<_, std::io::Error>(headers)
        });
        for (token, seconds) in [("first", 3), ("second", 4)] {
            let client = GitLabClient::new(
                &origin,
                GitLabAuth::PrivateToken(token.into()),
                Duration::from_secs(seconds),
            )?;
            client.list_merge_requests("owner/repo", "opened").await?;
        }
        let headers = peer.await??;
        assert!(headers[0].contains("private-token: first\r\n"));
        assert!(!headers[0].contains("second"));
        assert!(headers[1].contains("private-token: second\r\n"));
        assert!(!headers[1].contains("first"));
        Ok(())
    }
}
