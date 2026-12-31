use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ecom_jobs::Jobs;
use ecom_kernel::{
    Db, PluginHost, PluginSnapshot, Plugins, TenantContext, current_plugin_snapshot,
};
use ecom_test_support::{TestDb, seed_two_stores};

struct CountingHost {
    generation: AtomicU64,
}

#[async_trait::async_trait]
impl PluginHost for CountingHost {
    fn snapshot(&self) -> PluginSnapshot {
        PluginSnapshot::new(self.generation.load(Ordering::SeqCst))
    }
}

#[tokio::test]
async fn job_snapshot_is_stable() {
    let test = TestDb::new().await;
    let seeded = seed_two_stores(test.db()).await.unwrap();
    let db = Db::new(test.db().clone());
    let ctx = TenantContext::new(seeded.store_a, "system:test");
    let mut tx = db.begin(&ctx).await.unwrap();
    tx.enqueue("plugin.probe", "{}").await.unwrap();
    tx.commit().await.unwrap();

    let host = Arc::new(CountingHost {
        generation: AtomicU64::new(3),
    });
    let seen = Arc::new(AtomicU64::new(0));
    let pinned = Arc::new(AtomicU64::new(0));
    let host_for_job = host.clone();
    let seen_for_job = seen.clone();
    let pinned_for_job = pinned.clone();
    let mut jobs = Jobs::new(db.clone());
    jobs.hold_plugins(Arc::new(Plugins::new(host.clone())));
    jobs.handle("plugin.probe", move |ctx| {
        let host = host_for_job.clone();
        let seen = seen_for_job.clone();
        let pinned = pinned_for_job.clone();
        async move {
            seen.store(ctx.snapshot.generation(), Ordering::SeqCst);
            host.generation.store(9, Ordering::SeqCst);
            pinned.store(
                current_plugin_snapshot()
                    .map(|snapshot| snapshot.generation())
                    .unwrap_or(0),
                Ordering::SeqCst,
            );
            Ok(())
        }
    });
    jobs.run_once().await.unwrap();
    assert_eq!(seen.load(Ordering::SeqCst), 3);
    assert_eq!(pinned.load(Ordering::SeqCst), 3);
    assert_eq!(host.snapshot().generation(), 9);
}
