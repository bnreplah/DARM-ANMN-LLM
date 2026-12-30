//! The running node: what it serves, what its council has learned, and one
//! council turn at a time.

use darm_council::evidence::Trial;
use serde_json::{Value, json};
use std::time::Duration;

const QUICK: Duration = Duration::from_secs(4);
/// Longer than the node allows a turn.
const TURN: Duration = Duration::from_secs(180);
const MAX_ANSWER_TOKENS: u32 = 200;

#[derive(Clone)]
pub struct Node {
    http: reqwest::Client,
    api: String,
    console: String,
}

/// What one model said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub text: String,
    /// It ran out of room before it was done.
    pub cut_off: bool,
}

impl Reply {
    /// `None` when nothing was said, unless the room ran out saying it.
    fn read(body: &Value) -> Option<Self> {
        let choice = body.pointer("/choices/0")?;
        let cut_off = choice.get("finish_reason") == Some(&json!("length"));
        let text = choice.pointer("/message/content").and_then(Value::as_str);
        let text = text.unwrap_or_default().to_string();
        (cut_off || !text.trim().is_empty()).then_some(Self { text, cut_off })
    }
}

/// One answered question.
#[derive(Debug, Clone, Default)]
pub struct Answer {
    pub text: String,
    /// Decision id, when a council decided.
    pub decision: Option<String>,
    pub calls: u32,
    pub escalated: bool,
}

/// Both addresses are plain HTTP without credentials, so only this machine.
fn local(url: &str) -> Result<String, String> {
    let url = url.trim_end_matches('/');
    url.strip_prefix("http://")
        .and_then(|authority| authority.parse::<std::net::SocketAddr>().ok())
        .filter(|address| address.ip().is_loopback())
        .map(|_| url.to_string())
        .ok_or_else(|| format!("{url}: must look like http://127.0.0.1:9337"))
}

/// Read `id=..;levels=..;calls=..` from the council header.
fn read_header(header: &str, answer: &mut Answer) {
    for (key, value) in header.split(';').filter_map(|part| part.split_once('=')) {
        match key.trim() {
            "id" => answer.decision = Some(value.to_string()),
            "calls" => answer.calls = value.parse().unwrap_or(0),
            "escalated" => answer.escalated = value == "true",
            _ => {}
        }
    }
}

impl Node {
    pub fn new(api: &str, console: &str) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            http,
            api: local(api)?,
            console: local(console)?,
        })
    }

    /// Model ids the node lists; `None` when it does not answer.
    pub async fn models(&self) -> Option<Vec<String>> {
        let url = format!("{}/v1/models", self.api);
        let reply = self.http.get(url).timeout(QUICK).send().await.ok()?;
        let body: Value = reply.json().await.ok()?;
        let ids = body.get("data")?.as_array()?.iter();
        Some(
            ids.filter_map(|m| m.get("id")?.as_str())
                // Virtual models cannot sit on a council.
                .filter(|id| !matches!(*id, "darm" | "mesh" | "auto"))
                .map(str::to_string)
                .collect(),
        )
    }

    async fn tool(&self, name: &str, args: &Value) -> Option<Value> {
        let url = format!("{}/api/plugins/darm/tools/{name}", self.console);
        let reply = self.http.post(url).timeout(QUICK).json(args).send().await;
        let reply = reply.ok()?.error_for_status().ok()?;
        reply.json().await.ok()
    }

    pub async fn council(&self) -> Option<Value> {
        self.tool("darm_council_status", &json!({})).await
    }

    /// One reply from one model, bypassing the council.
    pub async fn chat(
        &self,
        model: &str,
        system: Option<&str>,
        user: &str,
        max_tokens: u32,
    ) -> Option<Reply> {
        let mut messages = vec![json!({"role": "user", "content": user})];
        if let Some(system) = system {
            messages.insert(0, json!({"role": "system", "content": system}));
        }
        let body = json!({
            "model": model,
            "messages": messages,
            "max_tokens": max_tokens,
            "temperature": 0,
        });
        let url = format!("{}/v1/chat/completions", self.api);
        let request = self.http.post(url).timeout(TURN).json(&body);
        let reply = request.send().await.ok()?.error_for_status().ok()?;
        Reply::read(&reply.json().await.ok()?)
    }

    /// Replace these models' router scores with what was just observed.
    pub async fn calibrate(&self, trials: &[Trial]) -> bool {
        // Within the node's limit for one call.
        for (i, chunk) in trials.chunks(4_000).enumerate() {
            let args = json!({"trials": chunk, "replace": i == 0});
            if self.tool("darm_router_calibrate", &args).await.is_none() {
                return false;
            }
        }
        true
    }

    /// Make the router forget its stored answers; how many there were.
    pub async fn router_forget(&self) -> Option<u64> {
        let reply = self.tool("darm_router_forget", &json!({})).await?;
        reply.get("forgotten")?.as_u64()
    }

    /// Tell the council whether its answer was right.
    pub async fn report(&self, decision: &str, helped: bool) -> bool {
        let args = json!({"id": decision, "helped": helped});
        let reply = self.tool("darm_council_feedback", &args).await;
        reply.is_some_and(|r| r.get("accepted") == Some(&Value::Bool(true)))
    }

    /// Ask the council one question. Memory is off in both directions: an
    /// answer remembered from an earlier round would look like learning.
    pub async fn ask(&self, prompt: &str) -> Result<Answer, String> {
        let body = json!({
            "model": "darm",
            "messages": [{"role": "user", "content": prompt}],
            "max_tokens": MAX_ANSWER_TOKENS,
            "temperature": 0,
            // Fresh every time: a remembered answer would measure nothing.
            "darm": {"council": true, "recall": false, "remember": false, "router": false},
        });
        let url = format!("{}/v1/chat/completions", self.api);
        let request = self.http.post(url).timeout(TURN).json(&body);
        let reply = request
            .send()
            .await
            .map_err(|_| "the node did not answer".to_string())?;
        let status = reply.status();
        let mut answer = Answer::default();
        if let Some(header) = reply.headers().get("x-darm-council") {
            read_header(header.to_str().unwrap_or_default(), &mut answer);
        }
        let body: Value = reply.json().await.unwrap_or_default();
        if !status.is_success() {
            let why = body.pointer("/error/message").and_then(Value::as_str);
            return Err(why.unwrap_or("the node refused the question").to_string());
        }
        let text = body.pointer("/choices/0/message/content");
        answer.text = text.and_then(Value::as_str).unwrap_or_default().into();
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_machine_and_only_real_headers() {
        assert!(Node::new("http://127.0.0.1:9337/", "http://[::1]:3131").is_ok());
        assert!(Node::new("http://192.168.1.4:9337", "http://127.0.0.1:3131").is_err());
        assert!(Node::new("http://127.0.0.1:1@evil.test", "http://127.0.0.1:3131").is_err());
        let mut answer = Answer::default();
        read_header("id=ab;levels=1;calls=6;escalated=true;x", &mut answer);
        assert_eq!(answer.decision.as_deref(), Some("ab"));
        assert_eq!((answer.calls, answer.escalated), (6, true));
    }

    #[test]
    fn a_reply_says_whether_it_ran_out_of_room() {
        let reply = |text: Value, why: &str| {
            Reply::read(&json!({"choices": [
                {"message": {"content": text}, "finish_reason": why}
            ]}))
        };
        assert!(!reply(json!("51"), "stop").unwrap().cut_off);
        assert!(reply(json!("15% is"), "length").unwrap().cut_off);
        assert!(reply(Value::Null, "length").unwrap().cut_off);
        assert_eq!(reply(json!(" "), "stop"), None);
        assert_eq!(Reply::read(&json!({})), None);
    }
}
