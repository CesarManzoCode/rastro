//! Enables the ClickHouse integration test only when `RASTRO_TEST_CLICKHOUSE_URL` is set.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(rastro_test_clickhouse)");
    println!("cargo::rerun-if-env-changed=RASTRO_TEST_CLICKHOUSE_URL");
    if std::env::var_os("RASTRO_TEST_CLICKHOUSE_URL").is_some() {
        println!("cargo::rustc-cfg=rastro_test_clickhouse");
    }
}
