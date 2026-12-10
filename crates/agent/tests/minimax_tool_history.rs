use agent::llm::{ChatMessage, LlmClient, LlmClientConfig, LlmPolicy, Provider};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

async fn respond(listener: &TcpListener, deltas: &[Value], finish_reason: &str) -> Value {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(&mut socket);
    let mut length = 0;
    let mut line = String::new();
    while reader.read_line(&mut line).await.unwrap() > 0 {
        if line.trim_end().is_empty() {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
        line.clear();
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).await.unwrap();
    let request = serde_json::from_slice(&body).unwrap();
    let mut sse = String::new();
    for delta in deltas {
        let chunk = json!({"id": "completion", "choices": [{"index": 0, "delta": delta}]});
        sse.push_str(&format!("data: {chunk}\n\n"));
    }
    let end = json!({"id": "completion", "choices": [{"index": 0, "delta": {}, "finish_reason": finish_reason}]});
    sse.push_str(&format!("data: {end}\n\ndata: [DONE]\n\n"));
    let response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}", sse.len());
    socket.write_all(response.as_bytes()).await.unwrap();
    request
}

#[tokio::test]
async fn streamed_assistant_reasoning_is_replayed_with_the_tool_call() {
    for (model, field) in [
        ("MiniMax-M4", "reasoning_content"),
        ("MiniMax-M3.1-Flash", "reasoning_content"),
        ("gateway-model", "thinking"),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let tool_call = json!({"index": 0, "id": "call_value", "type": "function", "function": {"name": "lookup", "arguments": "{}"}});
            respond(&listener, &[
                json!({(field): "check "}),
                json!({(field): "the value", "content": "Checking.", "tool_calls": [tool_call]}),
            ], "tool_calls").await;
            respond(&listener, &[json!({"content": "42"})], "stop").await
        });
        let client = LlmClient::new(LlmClientConfig {
            provider: Provider::OpenAI,
            model: model.into(),
            base_url,
            api_key: "fixture".into(),
            temperature: None,
            max_completion_tokens: None,
            extra_headers: Vec::new(),
            thinking: None,
            disable_cache_control: true,
            policy: LlmPolicy::default(),
        });
        let (tx, _rx) = mpsc::channel(32);
        let mut history = vec![ChatMessage::user("Check the value.")];
        let first = client
            .chat_completion(&history, &[], &tx, "fixture", None)
            .await
            .unwrap();
        let call_id = first.tool_calls[0].id.clone();
        history.push(ChatMessage::assistant(
            first.content,
            Some(first.tool_calls),
            first.thinking,
        ));
        history.push(ChatMessage::tool_result(call_id, "42"));
        let second = client
            .chat_completion(&history, &[], &tx, "fixture", None)
            .await
            .unwrap();
        assert_eq!(second.content.as_deref(), Some("42"));
        let request = server.await.unwrap();
        let assistant = &request["messages"][1];
        assert_eq!(assistant[field], "check the value", "{model}: {assistant}");
        let other = if field == "thinking" {
            "reasoning_content"
        } else {
            "thinking"
        };
        assert!(assistant.get(other).is_none());
        assert_eq!(assistant["content"], "Checking.");
        assert_eq!(assistant["tool_calls"][0]["id"], "call_value");
        assert_eq!(request["messages"][2]["tool_call_id"], "call_value");
    }
}
