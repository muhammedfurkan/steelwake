use steelwake_testing::TestClient;

#[tokio::test]
async fn health_and_module_routes_work() {
    let running = {{lib_name}}::app().unwrap().build().await.unwrap();
    let client = TestClient::new(&running);
    assert_eq!(client.get("/health").send().await.unwrap().text(), "ok");
    assert_eq!(client.get("/users").send().await.unwrap().text(), "users");
    assert_eq!(client.get("/nope").send().await.unwrap().status().as_u16(), 404);
}
