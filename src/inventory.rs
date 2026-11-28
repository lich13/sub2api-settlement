use crate::{
    error::{Error, Result},
    json::{flag, int, text},
    source::Source,
    store::{self, Store},
    time,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, RwLock};
#[derive(Clone)]
pub struct AccountSnapshot {
    pub rows: BTreeMap<i64, Value>,
    pub revision: String,
    pub checked_at: Value,
    pub error: Value,
    pub last_attempt: Option<Instant>,
    pub dirty: bool,
}
impl AccountSnapshot {
    pub fn active(&self) -> Vec<Value> {
        self.rows
            .values()
            .rev()
            .filter(|a| !flag(a, "deleted") && a["id"] == a["root_id"])
            .cloned()
            .collect()
    }
    pub fn state(&self) -> Value {
        let active = self.active();
        json!({"revision":self.revision,"checked_at":self.checked_at,"error":self.error,
            "active_ids":active.iter().map(|v|int(v,"id")).collect::<Vec<_>>(),
            "accounts":active.iter().map(|v|json!({"id":v["id"],"name":v["name"]})).collect::<Vec<_>>()})
    }
}
#[derive(Clone)]
pub struct Inventory {
    pub state: Arc<RwLock<AccountSnapshot>>,
    write_seq: Arc<AtomicU64>,
    persisted_seq: Arc<AtomicU64>,
    refresh_lock: Arc<Mutex<()>>,
    store: Store,
    source: Source,
}
impl Inventory {
    pub async fn active_snapshot(&self) -> (Value, Vec<Value>) {
        self.refresh(false).await;
        let snapshot = self.state.read().await;
        (snapshot.state(), snapshot.active())
    }
    pub async fn new(store: Store, source: Source) -> Result<Self> {
        let mut db = store.read().await?;
        let rows = store::all(&mut db, "SELECT * FROM accounts", &[])
            .await?
            .into_iter()
            .map(|r| (int(&r, "id"), r))
            .collect();
        Ok(Self {
            store,
            source,
            write_seq: Arc::new(AtomicU64::new(0)),
            persisted_seq: Arc::new(AtomicU64::new(0)),
            refresh_lock: Arc::new(Mutex::new(())),
            state: Arc::new(RwLock::new(AccountSnapshot {
                rows,
                revision: String::new(),
                checked_at: Value::Null,
                error: json!("账号状态尚未同步"),
                last_attempt: None,
                dirty: false,
            })),
        })
    }
    pub(crate) async fn needs_persist(&self) -> bool {
        self.persisted_seq.load(Ordering::Acquire) < self.write_seq.load(Ordering::Acquire)
            || self.state.read().await.dirty
    }
    pub(crate) async fn mark_persisted(&self, seq: u64) {
        let mut state = self.state.write().await;
        let prev = self.persisted_seq.fetch_max(seq, Ordering::AcqRel);
        if prev.max(seq) >= self.write_seq.load(Ordering::Acquire) {
            state.dirty = false;
        }
    }
    pub async fn refresh(&self, force: bool) -> Value {
        if !force
            && self
                .state
                .read()
                .await
                .last_attempt
                .is_some_and(|t| t.elapsed() < Duration::from_secs(4))
        {
            return self.state.read().await.state();
        }
        let guard = if force {
            Some(self.refresh_lock.lock().await)
        } else {
            self.refresh_lock.try_lock().ok()
        };
        let Some(_guard) = guard else {
            return self.state.read().await.state();
        };
        if !force
            && self
                .state
                .read()
                .await
                .last_attempt
                .is_some_and(|t| t.elapsed() < Duration::from_secs(4))
        {
            return self.state.read().await.state();
        }
        self.state.write().await.last_attempt = Some(Instant::now());
        let result=async{
            let raw=self.source.accounts().await?;let current:BTreeMap<_,_>=raw.iter().cloned().map(|a|(int(&a,"id"),a)).collect();
            if current.len()!=raw.len()||current.keys().any(|id|*id<=0){
                tracing::warn!("upstream account snapshot contained invalid or duplicate account ids");
                return Err(Error::unavailable());
            }
            let prior=self.state.read().await.rows.clone();
            let known=prior.iter().map(|(id,a)|(*id,int(a,"root_id"))).collect();
            let roots=roots(&current,&known)?;
            let mut rows:BTreeMap<_,_>=prior.iter().filter(|(id,_)|!current.contains_key(id)).map(|(id,a)|{let mut a=a.clone();a["deleted"]=json!(1);(*id,a)}).collect();
            for (id,a) in current{rows.insert(id,json!({"id":id,"name":a["name"],"platform":a["platform"],"status":a["status"],"deleted":i64::from(flag(&a,"deleted")),"root_id":roots[&id],"created_at":time::instant(text(&a,"created_at"))?}));}
            let stamp=time::now();
            let changed = rows != prior;
            {
                let mut state=self.state.write().await;
                if changed {
                    self.write_seq.fetch_add(1, Ordering::AcqRel);
                }
                state.dirty|=changed;
                if changed || state.revision.is_empty() {
                    state.revision=stamp.clone();
                }
                state.rows=rows;
                state.checked_at=json!(stamp);
                state.error=Value::Null;
            }
            if self.needs_persist().await
                && let Some(mut conn)=self.store.writes.try_acquire()
                    && store::exec(&mut conn,"BEGIN IMMEDIATE",&[]).await.is_ok(){
                        match self.persist_seq(&mut conn).await{Ok(seq)=>{store::exec(&mut conn,"COMMIT",&[]).await?;self.mark_persisted(seq).await;},Err(e)=>{let _=store::exec(&mut conn,"ROLLBACK",&[]).await;return Err(e);}}
                    }
            Ok::<(),Error>(())
        }.await;
        if let Err(err) = result {
            tracing::warn!(error = %err, "account inventory refresh failed");
            self.state.write().await.error = json!("账号状态核对失败，暂保留最近列表");
        }
        self.state.read().await.state()
    }
    pub async fn persist(&self, db: &mut sqlx::SqliteConnection) -> Result<()> {
        let _ = self.persist_seq(db).await?;
        Ok(())
    }
    pub(crate) async fn persist_seq(&self, db: &mut sqlx::SqliteConnection) -> Result<u64> {
        let (rows, seq) = {
            let state = self.state.read().await;
            (
                state.rows.values().cloned().collect::<Vec<_>>(),
                self.write_seq.load(Ordering::Acquire),
            )
        };
        for chunk in rows.chunks(256) {
            let mut q = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
                "INSERT INTO accounts(id,name,root_id,platform,status,deleted,created_at) ",
            );
            q.push_values(chunk, |mut b, row| {
                b.push_bind(int(row, "id"))
                    .push_bind(text(row, "name"))
                    .push_bind(int(row, "root_id"))
                    .push_bind(text(row, "platform"))
                    .push_bind(text(row, "status"))
                    .push_bind(int(row, "deleted"))
                    .push_bind(text(row, "created_at"));
            });
            q.push(
                " ON CONFLICT(id) DO UPDATE SET name=excluded.name,root_id=excluded.root_id,platform=excluded.platform,status=excluded.status,deleted=excluded.deleted,created_at=excluded.created_at WHERE accounts.name IS NOT excluded.name OR accounts.root_id IS NOT excluded.root_id OR accounts.platform IS NOT excluded.platform OR accounts.status IS NOT excluded.status OR accounts.deleted IS NOT excluded.deleted OR accounts.created_at IS NOT excluded.created_at",
            );
            q.build().execute(&mut *db).await?;
        }
        Ok(seq)
    }
}
pub fn roots(
    current: &BTreeMap<i64, Value>,
    known: &BTreeMap<i64, i64>,
) -> Result<BTreeMap<i64, i64>> {
    let mut roots = BTreeMap::new();
    for id in current.keys() {
        let mut aid = *id;
        let mut seen = HashSet::new();
        while let Some(a) = current.get(&aid) {
            let p = int(a, "parent_account_id");
            if p == 0 {
                break;
            }
            if !seen.insert(aid) {
                return Err(Error::invalid("账号归属循环"));
            }
            aid = p;
        }
        roots.insert(
            *id,
            if current.contains_key(&aid) {
                aid
            } else {
                *known.get(&aid).unwrap_or(&aid)
            },
        );
    }
    Ok(roots)
}
