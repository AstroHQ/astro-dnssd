//! Follows the TXT record of the `update-txt` example's service and prints each change. Run `update-txt` in another
//! terminal: each new text should arrive as added, and the one it replaced as removed

#[cfg(target_vendor = "apple")]
fn main() {
    use astro_dnssd::TxtQueryBuilder;
    use env_logger::Env;
    use std::time::{Duration, Instant};

    env_logger::Builder::from_env(Env::default().default_filter_or("info")).init();
    let mut query = TxtQueryBuilder::new("update-txt", "_http._tcp")
        .start()
        .expect("failed to start query");
    let end = Instant::now() + Duration::from_secs(30);
    while Instant::now() < end {
        for change in query
            .recv_timeout(Duration::from_secs(1))
            .expect("query stopped")
        {
            let what = if change.added { "added" } else { "removed" };
            println!(
                "{what} on interface {}: {:?}",
                change.interface_index, change.txt
            );
        }
    }
}

#[cfg(not(target_vendor = "apple"))]
fn main() {
    println!("TxtQuery is only on Apple platforms");
}
