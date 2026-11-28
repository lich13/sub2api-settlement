use super::*;
use crate::{
    billing::{self, BillRow, MatchedUsage, RequestDetail, UsageRow},
    json::{BILL_DETAIL_KEYS, array, flag, merge, without},
    money::{Decimal, allocate},
    store::exec,
};

/// R5 has two independent largest-remainder boundaries: account ID, then user ID.
/// With M>0, M_a + U*M_a/M has exactly the same ratios as M_a. Keeping M_a
/// avoids rounding the rational intermediate weights or changing independent bills.
pub fn vendor_allocations(
    cost: i64,
    creditor: i64,
    members: &[Value],
    usage: &[UsageRow],
    matched: &Value,
    manual: Option<&Value>,
) -> Result<Value> {
    let parsed = array(matched)
        .iter()
        .map(|r| {
            Ok(MatchedUsage {
                usage_id: int(r, "usage_id"),
                user_id: int(r, "user_id"),
                amount: Decimal::parse(text(r, "amount"))?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    vendor_allocations_compact(cost, creditor, members, usage, &parsed, manual)
}

fn vendor_allocations_compact(
    cost: i64,
    creditor: i64,
    members: &[Value],
    usage: &[UsageRow],
    matched: &[MatchedUsage],
    manual: Option<&Value>,
) -> Result<Value> {
    let roots = usage
        .iter()
        .map(|u| (u.id, u.root_id))
        .collect::<BTreeMap<_, _>>();
    let mut local = BTreeMap::<i64, BTreeMap<i64, Decimal>>::new();
    for u in usage {
        local
            .entry(u.root_id)
            .or_default()
            .entry(u.user_id)
            .or_insert_with(Decimal::zero)
            .add(&Decimal::parse(&u.amount)?);
    }
    let mut upstream = BTreeMap::<i64, BTreeMap<i64, Decimal>>::new();
    for r in matched {
        let root = roots.get(&r.usage_id).ok_or_else(Error::unavailable)?;
        upstream
            .entry(*root)
            .or_default()
            .entry(r.user_id)
            .or_insert_with(Decimal::zero)
            .add(&r.amount);
    }
    if let Some(manual) = manual {
        for r in array(&manual["local_unmatched"])
            .iter()
            .filter(|r| flag(r, "included"))
        {
            upstream
                .entry(int(r, "account_id"))
                .or_default()
                .entry(int(r, "user_id"))
                .or_insert_with(Decimal::zero)
                .add(&Decimal::parse(text(r, "amount"))?);
        }
    }
    let sum = |weights: &BTreeMap<i64, Decimal>| {
        let mut n = Decimal::zero();
        for v in weights.values() {
            n.add(v);
        }
        n
    };
    let upstream_total = sum(&upstream.iter().map(|(id, w)| (*id, sum(w))).collect());
    let from_local = manual.is_none() && !upstream_total.positive();
    let source = if from_local { &local } else { &upstream };
    let weights = members
        .iter()
        .map(|c| {
            let id = int(c, "account_id");
            (id, source.get(&id).map_or_else(Decimal::zero, sum))
        })
        .collect::<BTreeMap<_, _>>();
    let positive = weights.values().any(Decimal::positive);
    let account_shares = if positive {
        allocate(cost, &weights, -1, 60)?
    } else {
        json!([])
    };
    let share_by_account: BTreeMap<i64, i64> = array(&account_shares)
        .iter()
        .map(|a| (int(a, "user_id"), int(a, "amount_fen")))
        .collect();
    let mut accounts = Vec::with_capacity(members.len());
    for c in members {
        let aid = int(c, "account_id");
        let amount = share_by_account.get(&aid).copied().unwrap_or(0);
        let own = if manual.is_some() {
            source.get(&aid).cloned().unwrap_or_default()
        } else {
            source
                .get(&aid)
                .or(local.get(&aid))
                .cloned()
                .unwrap_or_default()
        };
        let has_own = own.values().any(Decimal::positive);
        let allocations = if positive && has_own {
            allocate(amount, &own, creditor, 60)?
        } else {
            json!([])
        };
        accounts.push(json!({
            "account_id": aid,
            "cycle_id": c["id"],
            "name": c["current_name"].as_str().unwrap_or(text(c, "name")),
            "amount_fen": if positive { json!(amount) } else { Value::Null },
            "weight": weights[&aid].to_string(),
            "total_consumption": local.get(&aid).map_or_else(Decimal::zero, sum).to_string(),
            "allocations": allocations,
        }));
    }
    Ok(
        json!({"accounts":accounts,"basis":if manual.is_some(){"manual_supplement"}else if from_local{"local_consumption"}else{"matched_upstream"},"can_confirm":positive}),
    )
}

impl Service {
    pub(super) async fn manual_config(db: &mut Db, entity: &Value) -> Result<Option<Value>> {
        if entity["manual_basis_id"].is_null() {
            return Ok(None);
        }
        let row = one(
            db,
            "SELECT config FROM manual_bill_bases WHERE id=?",
            &[entity["manual_basis_id"].clone()],
        )
        .await?;
        Ok(Some(serde_json::from_str(text(&row, "config"))?))
    }

    pub(super) async fn save_manual_basis(
        db: &mut Db,
        actor: &Value,
        period: i64,
        result: &Value,
    ) -> Result<Value> {
        if result["manual_basis"].is_null() {
            return Ok(Value::Null);
        }
        let compact = without(result.clone(), BILL_DETAIL_KEYS);
        let id = store::exec(
            db,
            "INSERT INTO manual_bill_bases(cycle_id,vendor_period_id,config,result,created_by,created_at) VALUES(NULL,?,?,?,?,?)",
            &[
                json!(period),
                json!(dumps(&result["manual_basis"])),
                json!(dumps(&compact)),
                actor["id"].clone(),
                json!(time::now()),
            ],
        )
        .await?
        .last_insert_rowid();
        audit(
            db,
            actor,
            "confirm_manual_basis",
            json!(id),
            &json!({
                "cycle_id": null,
                "vendor_period_id": period,
                "basis": result["manual_basis"],
                "amount": result["manual_summary"]["amount"],
                "digest": result["digest"],
            }),
        )
        .await?;
        Ok(json!(id))
    }

    pub async fn vendor_calculation(
        &self,
        db: &mut Db,
        pid: i64,
        end: &str,
        rows: Option<Arc<Vec<BillRow>>>,
        for_settlement: bool,
    ) -> Result<Value> {
        let names = Self::names(db).await?;
        self.vendor_calculation_basis(db, pid, end, rows, for_settlement, None, names)
            .await
    }

    pub(super) async fn vendor_calculation_with_names(
        &self,
        db: &mut Db,
        pid: i64,
        end: &str,
        for_settlement: bool,
        names: Arc<BTreeMap<i64, String>>,
    ) -> Result<Value> {
        self.vendor_calculation_basis(db, pid, end, None, for_settlement, None, names)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn vendor_calculation_basis(
        &self,
        db: &mut Db,
        pid: i64,
        end: &str,
        rows: Option<Arc<Vec<BillRow>>>,
        for_settlement: bool,
        manual_override: Option<Value>,
        names: Arc<BTreeMap<i64, String>>,
    ) -> Result<Value> {
        let period = one(db, "SELECT * FROM vendor_periods WHERE id=?", &[json!(pid)]).await?;
        let manual = if rows.is_none() {
            Self::manual_config(db, &period).await?
        } else {
            manual_override
        };
        let stored = if rows.is_none() && !period["bill_import_id"].is_null() {
            Some(
                one(
                    db,
                    "SELECT * FROM vendor_bill_imports WHERE id=? AND vendor_period_id=?",
                    &[period["bill_import_id"].clone(), json!(pid)],
                )
                .await?,
            )
        } else {
            None
        };
        let rows = match rows {
            Some(rows) => Some(rows),
            None => stored
                .as_ref()
                .map(|b| serde_json::from_str::<Vec<BillRow>>(text(b, "rows")).map(Arc::new))
                .transpose()?,
        };
        let need_details = rows.is_some() || manual.is_some();
        let members = Self::vendor_members(db, pid).await?;
        let (coverage_from, coverage_gaps) = Self::coverage_meta(db).await?;
        let root_ids = members
            .iter()
            .map(|c| int(c, "account_id"))
            .collect::<Vec<_>>();
        let root_revisions = if root_ids.is_empty() {
            BTreeMap::new()
        } else {
            store::all(
                db,
                "SELECT root_id,version FROM rust_root_versions WHERE root_id IN (SELECT value FROM json_each(?))",
                &[Value::String(dumps(&root_ids))],
            )
            .await?
            .into_iter()
            .map(|r| (int(&r, "root_id"), int(&r, "version")))
            .collect::<BTreeMap<_, _>>()
        };
        let mut usage = Vec::new();
        let mut details = BTreeMap::<i64, RequestDetail>::new();
        let mut versions = Vec::with_capacity(members.len());
        let mut gaps = Vec::new();
        let uniform_start = members.first().and_then(|first| {
            let s = text(first, "start");
            (members.len() > 1 && members.iter().all(|c| text(c, "start") == s)).then_some(s)
        });
        if let Some(shared_start) = uniform_start {
            use futures_util::TryStreamExt;
            use sqlx::Row;
            let roots_json = dumps(&root_ids);
            {
                let mut stream = sqlx::query(
                    "SELECT account_id,amount,created_at,id,root_id,user_id FROM usage WHERE root_id IN (SELECT value FROM json_each(?)) AND created_at>=? AND created_at<?",
                )
                .bind(&roots_json)
                .bind(shared_start)
                .bind(end)
                .fetch(&mut *db);
                while let Some(r) = stream.try_next().await? {
                    usage.push(UsageRow {
                        account_id: r.try_get(0)?,
                        amount: r.try_get(1)?,
                        created_at: r.try_get(2)?,
                        id: r.try_get(3)?,
                        root_id: r.try_get(4)?,
                        user_id: r.try_get(5)?,
                    });
                }
            }
            if need_details {
                let mut stream = sqlx::query(
                    "SELECT d.usage_id,d.payload FROM usage_details d JOIN usage u ON u.id=d.usage_id WHERE u.root_id IN (SELECT value FROM json_each(?)) AND u.created_at>=? AND u.created_at<?",
                )
                .bind(&roots_json)
                .bind(shared_start)
                .bind(end)
                .fetch(&mut *db);
                while let Some(r) = stream.try_next().await? {
                    details.insert(
                        r.try_get(0)?,
                        serde_json::from_str(r.try_get::<&str, _>(1)?)?,
                    );
                }
            }
            for c in &members {
                let aid = int(c, "account_id");
                versions.push(json!({"cycle_id":c["id"],"version":c["version"],"account_id":c["account_id"],"usage_version":root_revisions.get(&aid).copied().unwrap_or(0)}));
                if let Some(gap) = Self::coverage_error_from(&coverage_from, &coverage_gaps, c, end)
                {
                    gaps.push(json!({"account_id":c["account_id"],"warning":gap}));
                }
            }
        } else {
            for c in &members {
                let aid = int(c, "account_id");
                usage.extend(Self::usage(db, c, end).await?);
                if need_details {
                    details.extend(Self::details(db, c, end).await?);
                }
                versions.push(json!({"cycle_id":c["id"],"version":c["version"],"account_id":c["account_id"],"usage_version":root_revisions.get(&aid).copied().unwrap_or(0)}));
                if let Some(gap) = Self::coverage_error_from(&coverage_from, &coverage_gaps, c, end)
                {
                    gaps.push(json!({"account_id":c["account_id"],"warning":gap}));
                }
            }
        }
        usage.sort_unstable_by_key(|u| u.id);
        let end = end.to_owned();
        let permit = self
            .cpu
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| Error::unavailable())?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let (resolved, matched_usages) = if let Some(config) = &manual {
                let (r, m) = crate::manual_billing::reconcile_compact(
                    rows.as_deref().map_or(&[][..], Vec::as_slice),
                    &usage,
                    &details,
                    text(&period, "start"),
                    &end,
                    "proportional",
                    config,
                    &members.iter().map(|c| int(c, "account_id")).collect::<Vec<_>>(),
                )?;
                (Some(r), m)
            } else if let Some(r) = rows.as_ref() {
                let (r, m) = billing::reconcile_compact(
                    r,
                    &usage,
                    &details,
                    text(&period, "start"),
                    &end,
                    "proportional",
                )?;
                (Some(r), m)
            } else {
                (None, Vec::new())
            };
            let mut split = vendor_allocations_compact(
                int(&period, "cost_fen"),
                int(&period, "creditor_id"),
                &members,
                &usage,
                &matched_usages,
                manual.as_ref().and(resolved.as_ref()),
            )?;
            if let Some(r) = &resolved {
                let manual_by_account: BTreeMap<i64, Value> =
                    array(&r["manual_summary"]["accounts"])
                        .iter()
                        .map(|s| (int(s, "account_id"), s["amount"].clone()))
                        .collect();
                for account in split["accounts"]
                    .as_array_mut()
                    .ok_or_else(Error::unavailable)?
                {
                    if let Some(amt) = manual_by_account.get(&int(account, "account_id")) {
                        account["manual_amount"] = amt.clone();
                    }
                }
            }
            let has_bill = resolved.is_some();
            let eligible =
                has_bill && flag(&split, "can_confirm") && (manual.is_none() || gaps.is_empty());
            let rules = if manual.is_some() {
                "vendor-r5-manual-v1"
            } else {
                "vendor-r5-v1"
            };
            let rules_digest = digest(&json!({
                "rules_version": rules,
                "period_id": pid,
                "members": members.iter().map(|c| json!([c["id"], c["account_id"]])).collect::<Vec<_>>(),
                "cost_fen": period["cost_fen"],
                "creditor_id": period["creditor_id"],
                "start": period["start"],
                "end": end,
                "usage_version": digest(&usage),
                "coverage": gaps,
                "bill": resolved.as_ref().map(|r| &r["digest"]),
            }));
            let cost_fen = int(&period, "cost_fen");
            let exact_cost = Decimal::parse(&format!("{}.{:02}", cost_fen / 100, cost_fen % 100))?;
            let bill_difference = resolved
                .as_ref()
                .filter(|r| !r["total"].is_null())
                .map(|r| Decimal::parse(text(r, "total")).map(|t| exact_cost.subtract(&t)))
                .transpose()?;
            let difference = bill_difference
                .as_ref()
                .is_some_and(|d| d.rational() != Decimal::zero().rational())
                || resolved
                    .as_ref()
                    .is_some_and(|r| int(r, "unmatched_count") > 0)
                || !gaps.is_empty();
            let start_ok = flag(&period, "start_confirmed");
            let valid = if has_bill
                || !period["bill_import_id"].is_null()
                || !period["manual_basis_id"].is_null()
            {
                eligible
                    && period["bill_end"] == end
                    && period["bill_digest"] == rules_digest
                    && (!difference || flag(&period, "bill_difference_confirmed"))
            } else {
                start_ok && gaps.is_empty() && flag(&split, "can_confirm")
            };
            let group = json!({
                "id": pid,
                "vendor_id": period["vendor_id"],
                "name": period["name"],
                "version": period["version"],
                "cost_fen": period["cost_fen"],
                "creditor_id": period["creditor_id"],
                "start": period["start"],
                "end": end,
                "bill_end": period["bill_end"],
                "start_confirmed": start_ok,
                "member_ids": members.iter().map(|c| c["id"].clone()).collect::<Vec<_>>(),
                "basis": split["basis"],
                "bill_import_id": period["bill_import_id"],
                "pending_bill": !valid,
                "manual_basis_id": period["manual_basis_id"],
            });
            let mut own_counts = BTreeMap::<i64, usize>::new();
            for u in &usage {
                *own_counts.entry(u.root_id).or_default() += 1;
            }
            let split_accounts = array(&split["accounts"]);
            let mut calculations = Vec::with_capacity(members.len());
            for (idx, (c, a)) in members.iter().zip(split_accounts.iter()).enumerate() {
                let aid = int(c, "account_id");
                let record_count = own_counts.get(&aid).copied().unwrap_or(0);
                let mut cycle = c.clone();
                cycle["cost_fen"] = if valid {
                    a["amount_fen"].clone()
                } else {
                    Value::Null
                };
                let mut allocations = if valid {
                    a["allocations"].clone()
                } else {
                    json!([])
                };
                Self::apply_names(&mut allocations, &names);
                let mut calc = merge(
                    json!({
                        "cycle": cycle,
                        "end": end,
                        "vendor_period": group,
                        "total_consumption": a["total_consumption"],
                        "allocations": allocations,
                        "record_count": record_count,
                        "digest": rules_digest,
                        "can_settle": valid && start_ok,
                        "allocation_pending": !valid,
                        "data_quality": if gaps.is_empty() {
                            "complete"
                        } else if has_bill {
                            "upstream_difference"
                        } else {
                            "incomplete"
                        },
                        "coverage_warnings": gaps,
                    }),
                    super::cycles::start_meta(c),
                );
                if !valid {
                    calc["cost_warning"] = if has_bill
                        || !period["bill_import_id"].is_null()
                        || !period["manual_basis_id"].is_null()
                    {
                        json!("请导入或重新确认本窗口的账号组账单")
                    } else if !start_ok {
                        json!("请先确认账号组起点")
                    } else if !gaps.is_empty() {
                        gaps[0]["warning"].clone()
                    } else {
                        json!("当前窗口暂无正金额本地消费，请先产生消费或导入账单")
                    };
                }
                if let Some(r) = &resolved {
                    // Members share one import; snapshots retain its identity and the member split.
                    calc["bill"] = merge(
                        without(
                            r.clone(),
                            &[
                                "matched",
                                "unmatched",
                                "outside",
                                "weights",
                                "local_unmatched",
                                "manual_weights",
                                "manual_basis",
                            ],
                        ),
                        json!({
                            "rules_version": rules,
                            "billable_cost_fen": if valid { a["amount_fen"].clone() } else { Value::Null },
                            "import_id": period["bill_import_id"],
                            "file_hash": stored.as_ref().map(|b| &b["file_hash"]),
                            "basis": split["basis"],
                            "group_cost_fen": period["cost_fen"],
                        }),
                    );
                }
                if for_settlement && idx == 0 {
                    calc["vendor_basis"] = json!({
                        "bill": resolved.as_ref().map(|r| without(r.clone(), BILL_DETAIL_KEYS)),
                        "split": split,
                        "versions": versions,
                    });
                }
                calculations.push(calc);
            }
            for a in split["accounts"]
                .as_array_mut()
                .ok_or_else(Error::unavailable)?
            {
                Self::apply_names(&mut a["allocations"], &names);
            }
            let bill_total_fen = resolved.as_ref().map(|r| {
                if manual.is_some() {
                    r["upstream_total_fen"].clone()
                } else {
                    r["cost_fen"].clone()
                }
            });
            let result = merge(
                resolved.unwrap_or(json!({})),
                json!({
                    "vendor_period": group,
                    "version": period["version"],
                    "digest": rules_digest,
                    "rules_version": rules,
                    "cost_fen": period["cost_fen"],
                    "bill_total_fen": bill_total_fen,
                    "billable_cost_fen": period["cost_fen"],
                    "accounts": split["accounts"],
                    "basis": split["basis"],
                    "can_confirm": eligible,
                    "difference_required": difference,
                    "difference_amount": bill_difference.map(|d| d.to_string()),
                    "coverage_warnings": gaps,
                    "end": end,
                }),
            );
            Ok(json!({
                "result": result,
                "versions": versions,
                "period": period,
                "calculations": calculations,
            }))
        })
        .await
        .map_err(|_| Error::unavailable())?
    }
    async fn verify_vendor_prepared(db: &mut Db, p: &Value) -> Result<()> {
        let current = one(
            db,
            "SELECT * FROM vendor_periods WHERE id=?",
            &[p["period"]["id"].clone()],
        )
        .await?;
        if current["status"] != "open" || current["version"] != p["period"]["version"] {
            return Err(Error::conflict("账号组周期已变化，请重新预览"));
        }
        let members = Self::vendor_members(db, int(&current, "id")).await?;
        if members.len() != array(&p["versions"]).len() {
            return Err(Error::conflict("成员已变化，请重新预览"));
        }
        for v in array(&p["versions"]) {
            if !members
                .iter()
                .any(|c| c["id"] == v["cycle_id"] && c["version"] == v["version"])
                || store::revision(db, int(v, "account_id")).await? != int(v, "usage_version")
            {
                return Err(Error::conflict("成员或消费记录已变化，请重新预览"));
            }
        }
        Ok(())
    }
    pub async fn vendor_bill_preview(
        &self,
        actor: &Value,
        pid: i64,
        data: &Value,
    ) -> Result<Value> {
        admin(actor)?;
        if data["allocation_mode"]
            .as_str()
            .is_some_and(|m| m != "proportional")
        {
            return Err(Error::invalid("账号组账单只支持比例分摊"));
        }
        let end = time::instant(text(data, "end"))?;
        let mut db = self.store.read().await?;
        let ids = Self::vendor_members(&mut db, pid)
            .await?
            .iter()
            .map(|c| c["id"].clone())
            .collect::<Vec<_>>();
        drop(db);
        self.sync_selection(&ids, &end, None).await?;
        let mut db = self.store.read().await?;
        self.fresh(&mut db).await?;
        let period = one(
            &mut db,
            "SELECT * FROM vendor_periods WHERE id=?",
            &[json!(pid)],
        )
        .await?;
        if period["version"] != data["version"] || period["status"] != "open" {
            return Err(Error::conflict("账号组周期已变化，请刷新"));
        }
        if end > time::now()
            || end.as_str() <= text(&period, "start")
            || period["end"].as_str().is_some_and(|e| e != end)
        {
            return Err(Error::invalid("账单截止时间无效"));
        }
        let manual = data
            .get("manual_basis")
            .map(crate::manual_billing::normalize)
            .transpose()?;
        let local_only = manual.as_ref().is_some_and(|m| m["source"] == "local_only");
        if local_only && (!text(data, "csv").is_empty() || !data["import_id"].is_null()) {
            return Err(Error::invalid("仅用本地记录时不能同时上传或沿用账单"));
        }
        let (rows, file_name, file_hash) = if local_only {
            (Vec::new(), Value::Null, Value::Null)
        } else if !data["import_id"].is_null() {
            let b = one(
                &mut db,
                "SELECT * FROM vendor_bill_imports WHERE id=? AND vendor_period_id=?",
                &[data["import_id"].clone(), json!(pid)],
            )
            .await?;
            (
                serde_json::from_str::<Vec<BillRow>>(text(&b, "rows"))?,
                b["file_name"].clone(),
                b["file_hash"].clone(),
            )
        } else {
            let csv = text(data, "csv").to_owned();
            let hash = json!(crate::json::hash(csv.as_bytes()));
            let filename = json!(billing::sanitize_file_name(text(data, "file_name")));
            let permit = self
                .cpu
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| Error::unavailable())?;
            let rows = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                billing::parse_csv_rows(&csv)
            })
            .await
            .map_err(|_| Error::unavailable())??;
            (rows, filename, hash)
        };
        let rows = Arc::new(rows);
        let names = Self::names(&mut db).await?;
        let mut prepared = self
            .vendor_calculation_basis(&mut db, pid, &end, Some(rows.clone()), false, manual, names)
            .await?;
        prepared["result"]["file_name"] = file_name;
        prepared["result"]["file_hash"] = file_hash;
        db.commit().await?;
        #[derive(serde::Serialize)]
        struct VendorPreviewPayload<'a> {
            period: &'a Value,
            result: &'a Value,
            rows: &'a [BillRow],
            versions: &'a Value,
        }
        let payload = dumps(&VendorPreviewPayload {
            period: &prepared["period"],
            result: &prepared["result"],
            rows: &rows,
            versions: &prepared["versions"],
        });
        let id = uuid::Uuid::new_v4().simple().to_string();
        let expires = time::after(600);
        let mut write = self.store.write().await?;
        Self::verify_vendor_prepared(&mut write, &prepared).await?;
        exec(
            &mut write,
            "DELETE FROM vendor_bill_previews WHERE expires_at<?",
            &[json!(time::now())],
        )
        .await?;
        exec(
            &mut write,
            "DELETE FROM vendor_bill_previews WHERE vendor_period_id=? AND actor_id=?",
            &[json!(pid), actor["id"].clone()],
        )
        .await?;
        exec(
            &mut write,
            "INSERT INTO vendor_bill_previews VALUES(?,?,?,?,?)",
            &[
                json!(id),
                actor["id"].clone(),
                json!(pid),
                Value::String(payload),
                json!(expires),
            ],
        )
        .await?;
        write.commit().await?;
        Ok(merge(
            prepared["result"].clone(),
            json!({"id":id,"expires_at":expires}),
        ))
    }
    pub async fn prepare_vendor_bill(
        &self,
        actor: &Value,
        pid: i64,
        data: &Value,
    ) -> Result<Value> {
        admin(actor)?;
        let mut db = self.store.read().await?;
        let p = one(
            &mut db,
            "SELECT * FROM vendor_bill_previews WHERE id=? AND actor_id=? AND vendor_period_id=?",
            &[data["preview_id"].clone(), actor["id"].clone(), json!(pid)],
        )
        .await?;
        if text(&p, "expires_at") <= time::now().as_str() {
            return Err(Error::conflict("账单预览已过期"));
        }
        let mut p: Value = serde_json::from_str(text(&p, "payload"))?;
        let ids = array(&p["versions"])
            .iter()
            .map(|v| v["cycle_id"].clone())
            .collect::<Vec<_>>();
        let end = text(&p["result"], "end").to_owned();
        drop(db);
        self.sync_selection(&ids, &end, None).await?;
        let mut db = self.store.read().await?;
        self.fresh(&mut db).await?;
        Self::verify_vendor_prepared(&mut db, &p).await?;
        let names = Self::names(&mut db).await?;
        self.vendor_calculation_basis(
            &mut db,
            pid,
            &end,
            Some(Arc::new(serde_json::from_value(p["rows"].take())?)),
            false,
            p["result"].get("manual_basis").cloned(),
            names,
        )
        .await
    }
    pub async fn confirm_vendor_bill(
        &self,
        db: &mut Db,
        actor: &Value,
        pid: i64,
        data: &Value,
        prepared: Option<Value>,
    ) -> Result<Value> {
        admin(actor)?;
        self.fresh(db).await?;
        let saved = one(
            db,
            "SELECT * FROM vendor_bill_previews WHERE id=? AND actor_id=? AND vendor_period_id=?",
            &[data["preview_id"].clone(), actor["id"].clone(), json!(pid)],
        )
        .await?;
        if text(&saved, "expires_at") <= time::now().as_str() {
            return Err(Error::conflict("账单预览已过期"));
        }
        let p: Value = serde_json::from_str(text(&saved, "payload"))?;
        let fresh = prepared.ok_or_else(Error::unavailable)?;
        Self::verify_vendor_prepared(db, &fresh).await?;
        if p["period"]["version"] != data["version"]
            || p["result"]["digest"] != fresh["result"]["digest"]
            || p["period"]["version"] != fresh["period"]["version"]
        {
            return Err(Error::conflict("账单依据已变化，请重新预览"));
        }
        let r = &fresh["result"];
        if !flag(r, "can_confirm") {
            return Err(Error::invalid("没有正金额匹配或本地消费依据，无法分摊"));
        }
        if !flag(&fresh["period"], "start_confirmed") {
            return Err(Error::conflict("请先确认账号组起点"));
        }
        let difference_confirmed = flag(r, "difference_required");
        let outside_confirmed = int(r, "outside_count") > 0;
        let local_only = r["manual_basis"]["source"] == "local_only";
        let b = if local_only {
            json!({"id":null})
        } else {
            exec(db,"INSERT INTO vendor_bill_imports(vendor_period_id,file_name,file_hash,rows,created_by,created_at) VALUES(?,?,?,?,?,?) ON CONFLICT(vendor_period_id,file_hash) DO NOTHING",&[json!(pid),p["result"]["file_name"].clone(),p["result"]["file_hash"].clone(),json!(dumps(&p["rows"])),actor["id"].clone(),json!(time::now())]).await?;
            one(
                db,
                "SELECT id FROM vendor_bill_imports WHERE vendor_period_id=? AND file_hash=?",
                &[json!(pid), p["result"]["file_hash"].clone()],
            )
            .await?
        };
        let basis_id = Self::save_manual_basis(db, actor, pid, r).await?;
        exec(
            db,
            "UPDATE vendor_periods SET manual_basis_id=? WHERE id=?",
            &[basis_id, json!(pid)],
        )
        .await?;
        exec(db,"UPDATE vendor_periods SET bill_import_id=?,bill_end=?,bill_digest=?,bill_difference_confirmed=?,version=version+1 WHERE id=?",&[b["id"].clone(),r["end"].clone(),r["digest"].clone(),json!(i64::from(difference_confirmed)),json!(pid)]).await?;
        for a in array(&r["accounts"]) {
            exec(db,"UPDATE cycles SET cost_fen=?,bill_end=?,cost_source='vendor_bill',version=version+1 WHERE id=? AND vendor_period_id=?",&[a["amount_fen"].clone(),r["end"].clone(),a["cycle_id"].clone(),json!(pid)]).await?;
        }
        exec(
            db,
            "DELETE FROM vendor_bill_previews WHERE vendor_period_id=?",
            &[json!(pid)],
        )
        .await?;
        audit(db,actor,"confirm_vendor_bill",json!(pid),&json!({"import_id":b["id"],"file_hash":p["result"]["file_hash"],"digest":r["digest"],"cost_fen":r["cost_fen"],"bill_total_fen":r["bill_total_fen"],"basis":r["basis"],"accept_difference":difference_confirmed,"accept_outside":outside_confirmed})).await?;
        Ok(json!({"id":pid,"version":int(&fresh["period"],"version")+1,"import_id":b["id"]}))
    }
    pub async fn vendor_unmatched_csv(
        &self,
        actor: &Value,
        pid: i64,
        preview: &str,
    ) -> Result<Vec<u8>> {
        admin(actor)?;
        let mut db = self.store.read().await?;
        let p = one(
            &mut db,
            "SELECT * FROM vendor_bill_previews WHERE id=? AND actor_id=? AND vendor_period_id=?",
            &[json!(preview), actor["id"].clone(), json!(pid)],
        )
        .await?;
        if text(&p, "expires_at") <= time::now().as_str() {
            return Err(Error::conflict("账单预览已过期，请重新匹配"));
        }
        let p: Value = serde_json::from_str(text(&p, "payload"))?;
        Self::verify_vendor_prepared(&mut db, &p).await?;
        if !p["result"]["manual_basis"].is_null() {
            return super::operations::manual_basis_csv(&p["result"]);
        }
        super::operations::csv_bytes(
            &[
                "CSV 行号",
                "请求时间（UTC）",
                "模型",
                "请求标识",
                "上游扣费（元，原始精度）",
                "未匹配原因",
            ],
            super::operations::unmatched_and_outside(&p["result"]).map(|(r, outside)| {
                vec![
                    int(r, "row").to_string(),
                    text(r, "created_at").to_owned(),
                    text(r, "model").to_owned(),
                    text(r, "request_id").to_owned(),
                    text(r, "amount").to_owned(),
                    super::operations::unmatched_csv_reason(r, outside).to_owned(),
                ]
            }),
        )
    }
}
