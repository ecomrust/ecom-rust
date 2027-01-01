use ecom_plugin_sdk::test::FakeHost;

#[test]
fn fake_host_denies_ungranted() {
    let host = FakeHost::default();
    let err = host
        .http_send("api.acme.example")
        .expect_err("ungranted import");
    assert_eq!(err, "capability_denied");
    FakeHost::default()
        .grant("http", "api.acme.example")
        .http_send("api.acme.example")
        .expect("granted import");
}
