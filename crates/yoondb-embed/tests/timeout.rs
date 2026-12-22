use std::time::{Duration, Instant};

use yoondb_embed::{EmbeddingProvider, OllamaEmbedder, OpenAiCompatEmbedder};

/// 응답하지 않는 주소에 연결할 때도 지정한 제한 시간을 지킨다.
#[test]
fn unreachable_server_fails_within_the_given_timeout() {
    let url = "http://10.255.255.1:11434";
    let providers: [Box<dyn EmbeddingProvider>; 2] = [
        Box::new(OllamaEmbedder::new(url, "m", 1)),
        Box::new(OpenAiCompatEmbedder::new(url, "m", None, 1)),
    ];
    for provider in providers {
        let started = Instant::now();
        assert!(provider.embed_batch(&["x".to_string()]).is_err());
        assert!(started.elapsed() < Duration::from_secs(4), "took {:?}", started.elapsed());
    }
}
