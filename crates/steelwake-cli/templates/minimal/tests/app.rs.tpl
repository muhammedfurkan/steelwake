use steelwake_testing::TestClient;

#[tokio::test]
async fn root_says_hello() {
    let running = {{lib_name}}::app().unwrap().build().await.unwrap();
    let client = TestClient::new(&running);
    let response = client.get("/").send().await.unwrap();
    assert_eq!(response.status().as_u16(), 200);
    assert!(response.text().contains("Hello"));
}

#[tokio::test]
async fn health_is_ok_and_unknown_paths_are_problem_json() {
    let running = {{lib_name}}::app().unwrap().build().await.unwrap();
    let client = TestClient::new(&running);
    assert_eq!(client.get("/health").send().await.unwrap().text(), "ok");
    let missing = client.get("/nope").send().await.unwrap();
    assert_eq!(missing.status().as_u16(), 404);
    assert_eq!(missing.header("content-type"), Some("application/problem+json"));
}
