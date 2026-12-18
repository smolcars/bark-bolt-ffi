use std::time::Duration;

/// watchmand creates a registered board's VTXO asynchronously after confirmation.
pub async fn sync_until_registered(wallet: &super::Wallet) {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            wallet.sync().await.unwrap();
            if wallet.pending_boards().await.unwrap().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("watchmand did not complete the confirmed board");
}
