use super::*;
use crate::ws_rpc_shell_store::ShellStore;
use std::{sync::Weak, time::Duration};

struct Trigger {
    id: String,
    delivery: Option<String>,
    due: Option<String>,
    delay: i64,
}

pub(super) fn recover(db: &SqliteKernel) -> Db<()> {
    let interrupted = db.read(|db| {
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM scheduled_tasks WHERE last_run_status='running')",
            [],
            |r| r.get::<_, bool>(0),
        )?)
    })?;
    if !interrupted {
        return Ok(());
    }
    db.submit_write(|tx|{
        let now:String=tx.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')",[],|r|r.get(0))?;
        let mut stmt=tx.prepare("SELECT task_id FROM scheduled_tasks WHERE last_run_status='running'")?;
        let ids=stmt.query_map([],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        for id in ids{
            let next=store::find(tx,&id,false).ok().flatten().and_then(|task|
                schedule::next(tx,&task["schedule"],&now,task["enabled"]==true).ok().flatten());
            tx.execute("UPDATE scheduled_tasks SET last_run_status='failed',last_run_error='Run was interrupted by a server restart.',
                next_run_at=?,updated_at=?,run_count=run_count+1 WHERE task_id=? AND last_run_status='running'",params![next,now,id])?;
            tx.execute("UPDATE scheduled_task_webhook_deliveries SET outcome='dispatch_failed',error='Server restarted during dispatch.'
                WHERE task_id=?1 AND delivery_id IN (SELECT delivery_id FROM scheduled_task_webhook_pending WHERE task_id=?1 AND state='running')",[&id])?;
            tx.execute("DELETE FROM scheduled_task_webhook_pending WHERE task_id=? AND state='running'",[&id])?;
        }
        Ok(())
    })
}

fn next(db: &Connection) -> Db<Option<Trigger>> {
    Ok(db.query_row("SELECT id,delivery,due,at_ms-CAST(unixepoch('subsec')*1000 AS INTEGER) FROM (
        SELECT task_id AS id,NULL AS delivery,next_run_at AS due,CAST(unixepoch(next_run_at,'subsec')*1000 AS INTEGER) AS at_ms
        FROM scheduled_tasks WHERE enabled=1 AND next_run_at IS NOT NULL AND last_run_status!='running'
        UNION ALL SELECT s.task_id,p.delivery_id,NULL,p.due_at FROM scheduled_task_webhook_pending p
        JOIN scheduled_tasks s ON s.task_id=p.task_id WHERE s.enabled=1 AND s.last_run_status!='running'
          AND p.state IN ('pending','dispatching') AND json_extract(s.schedule_json,'$.type')='webhook'
        ) WHERE at_ms IS NOT NULL ORDER BY at_ms,id LIMIT 1",[],|r|Ok(Trigger{
            id:r.get(0)?,delivery:r.get(1)?,due:r.get(2)?,delay:r.get(3)?
        })).optional()?)
}

pub(super) async fn run(shell: Weak<ShellStore>, updates: watch::Sender<()>) {
    let mut changed = updates.subscribe();
    loop {
        changed.borrow_and_update();
        let Some(store) = shell.upgrade() else {
            return;
        };
        let db = store.sqlite().clone();
        let delay = match tokio::task::spawn_blocking(move || db.read(next)).await {
            Ok(Ok(Some(job))) if job.delay <= 0 => {
                let sender = updates.clone();
                match tokio::task::spawn_blocking(move || {
                    execute::execute(&store, &sender, job.id, job.delivery, job.due)
                })
                .await
                {
                    Ok(Ok(_)) => continue,
                    _ => Some(Duration::from_secs(5)),
                }
            }
            Ok(Ok(Some(job))) => {
                Some(Duration::from_millis(job.delay as u64).min(Duration::from_secs(3600)))
            }
            Ok(Ok(None)) => None,
            _ => Some(Duration::from_secs(30)),
        };
        if !wait_for_work(&mut changed, delay).await {
            return;
        }
    }
}

async fn wait_for_work(changed: &mut watch::Receiver<()>, delay: Option<Duration>) -> bool {
    let Some(delay) = delay else {
        return changed.changed().await.is_ok();
    };
    tokio::select! {
        _ = tokio::time::sleep(delay) => true,
        result = changed.changed() => result.is_ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn an_empty_queue_only_wakes_for_changes_or_shutdown() {
        let (tx, mut rx) = watch::channel(());
        {
            let mut idle = std::pin::pin!(wait_for_work(&mut rx, None));
            tokio::select! {
                biased;
                _ = &mut idle => panic!("idle worker woke without a change"),
                _ = tokio::time::sleep(Duration::from_secs(86400)) => {}
            }
            tx.send_replace(());
            assert!(idle.await);
        }
        drop(tx);
        assert!(!wait_for_work(&mut rx, None).await);
    }
}
