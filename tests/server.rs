//! The API's keys, against the running server.
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const BINARY: &str = env!("CARGO_BIN_EXE_search-headless");
const FIRST: &str = "first-0123456789abcdef0123456789abcdef";
const SECOND: &str = "second-0123456789abcdef0123456789abcdef";

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn serve(listen: &str) -> Command {
    let mut cmd = Command::new(BINARY);
    cmd.args(["serve", "--listen", listen]).env_remove("SEARCH_HEADLESS_API_TOKEN").stderr(Stdio::piped());
    cmd
}

#[tokio::test(flavor = "multi_thread")]
async fn each_persons_key_opens_the_api_and_no_other_does() {
    let listen = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().to_string();
    let _server = Server(
        serve(&listen)
            .env("SEARCH_HEADLESS_API_TOKEN", FIRST)
            .env("SEARCH_HEADLESS_API_TOKEN_SECOND", SECOND)
            .spawn()
            .unwrap(),
    );
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    // The key is looked at first, so an empty body tells whether it was taken.
    let ask = |auth: String| {
        let request = client.post(format!("http://{listen}/v1/search")).header("authorization", auth);
        request.header("content-type", "application/json").body("{}").send()
    };
    for _ in 0..100 {
        if ask(String::new()).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    for (auth, status) in [
        (format!("Bearer {FIRST}"), 422),
        (format!("Bearer {SECOND}"), 422),
        (format!("Bearer {FIRST}{SECOND}"), 401),
        ("Bearer ".to_string(), 401),
        (String::new(), 401),
    ] {
        assert_eq!(ask(auth).await.unwrap().status().as_u16(), status);
    }
}

#[test]
fn a_missing_or_weak_key_stops_the_server_without_being_shown() {
    let none = serve("127.0.0.1:0").output().unwrap();
    assert!(!none.status.success());
    let weak = serve("127.0.0.1:0")
        .env("SEARCH_HEADLESS_API_TOKEN", FIRST)
        .env("SEARCH_HEADLESS_API_TOKEN_SECOND", "weak-key")
        .output()
        .unwrap();
    assert!(!weak.status.success());
    let said = String::from_utf8(weak.stderr).unwrap();
    assert!(said.contains("SEARCH_HEADLESS_API_TOKEN_SECOND") && !said.contains("weak-key"), "{said}");
}
