import React, { memo, useEffect, useMemo, useRef, useState } from "react";
import { ChevronDown } from "./Icons";
import {
  ManualBillingEditor,
  canonicalManualBasis,
  useManualBilling,
} from "./ManualBilling";
import {
  api,
  money,
  costInput,
  amountPattern,
  inputDate,
  fromInput,
  date,
  consumption,
  billedMoney,
  exportUnmatchedCsv,
  readCsvFile,
} from "./api";
import { FormError } from "./Forms";
import { Modal, Select } from "./Modal";
import type {
  Account,
  Catalog,
  Cycle,
  LocalUnmatched,
  Vendor,
  VendorPeriod,
  VendorBillPreview,
  Overview,
} from "./types";

export function expandVendorSelection(ids: number[], periods: VendorPeriod[]) {
  const selected = new Set(ids);
  for (const p of periods) {
    const members = p.members?.map((c) => c.id) || p.member_ids || [];
    if (members.some((id) => selected.has(id))) {
      for (const id of members) selected.add(id);
    }
  }
  return [...selected].sort((a, b) => a - b);
}

export type GroupAction = "create" | "edit" | "add" | "renew";

export function currentPeriod(v: Vendor) {
  return (
    v.periods.find((p) => p.status === "open" && !p.end) ||
    v.periods.find((p) => p.status === "open")
  );
}

function groupCandidates(accounts: Account[]) {
  return accounts.filter(
    (a) =>
      a.kind === "unconfigured" &&
      !a.deleted &&
      !a.vendor_id &&
      a.cycle?.status !== "open",
  );
}

export function visibleVendorGroups(
  vendors: Vendor[],
  accounts: Account[],
  query: string,
  filter: string,
) {
  const q = query.trim().toLowerCase();
  const accountById = q ? new Map(accounts.map((a) => [a.id, a])) : null;
  return vendors
    .filter(
      (v) =>
        !v.archived_at &&
        (filter === "all" ||
          filter === "paid" ||
          (filter === "open" && currentPeriod(v))),
    )
    .flatMap((vendor) => {
      const period = currentPeriod(vendor);
      const last = period || vendor.periods[0];
      const members = (
        vendor.current_members ||
        last?.members?.map((c) => ({
          account_id: c.account_id,
          name: c.current_name || c.name,
          account_deleted: c.account_deleted,
          renewal_excluded: false,
        })) ||
        []
      ).filter((m) => !m.account_deleted);
      if (
        q &&
        !`${vendor.name} ${members
          .map((m) => accountById!.get(m.account_id)?.name || m.name)
          .join(" ")}`
          .toLowerCase()
          .includes(q)
      ) {
        return [];
      }
      return [{ vendor, period, last, members }];
    });
}

export const VendorGroups = memo(function VendorGroups({
  vendors,
  accounts,
  admin,
  query,
  filter,
  groups,
  onSettle,
  onManage,
  onDetail,
  totals,
  selected = [],
  onToggle,
}: {
  vendors: Vendor[];
  accounts: Account[];
  admin: boolean;
  query: string;
  filter: string;
  groups?: ReturnType<typeof visibleVendorGroups>;
  onSettle: (ids: number[]) => void;
  onManage: (id: number, action?: Exclude<GroupAction, "create">) => void;
  onDetail: (id: number) => void;
  totals?: Overview["vendor_totals"];
  selected?: number[];
  onToggle?: (ids: number[]) => void;
}) {
  const visible = useMemo(
    () => groups ?? visibleVendorGroups(vendors, accounts, query, filter),
    [groups, vendors, accounts, query, filter],
  );
  const accountById = useMemo(
    () => new Map(accounts.map((a) => [a.id, a])),
    [accounts],
  );
  const selectedSet = useMemo(() => new Set(selected), [selected]);
  const totalsByPeriod = useMemo(
    () =>
      new Map(
        (totals || []).map((t) => [
          t.id,
          new Map(t.members.map((m) => [m.cycle_id, m])),
        ]),
      ),
    [totals],
  );
  return (
    <div className="vendor-groups">
      {visible.map(({ vendor: v, period: p, last, members }) => {
        const cycleByAccount = new Map(
          (last?.members || []).map((c) => [c.account_id, c]),
        );
        const periodTotals = p ? totalsByPeriod.get(p.id) : undefined;
        return (
          <details className="vendor-group" key={v.id}>
            <summary>
              {admin && onToggle && p && (
                <input
                  type="checkbox"
                  aria-label={`选择账号组 ${v.name}`}
                  checked={
                    !!p.members?.length &&
                    p.members.every((c) => selectedSet.has(c.id))
                  }
                  onClick={(e) => e.stopPropagation()}
                  onChange={() => onToggle(p.members?.map((c) => c.id) || [])}
                />
              )}
              <div className="vendor-heading">
                <strong>{v.name}</strong>
                <small>
                  {members.length} 个账号 ·{" "}
                  {p
                    ? `${date(p.start)} 起 · ${p.start_confirmed ? "进行中" : "起点待确认"}`
                    : "已结算／待续费"}
                </small>
              </div>
              <div className="vendor-total">
                <small>{p ? "当期总成本" : "上期总成本"}</small>
                <b className="amount">{money(last?.cost_fen ?? v.cost_fen)}</b>
              </div>
              <span>{last?.creditor_name || v.creditor_name || "—"}</span>
              <ChevronDown size={16} />
            </summary>
            <div className="vendor-members">
              {members.map((m) => {
                const c = cycleByAccount.get(m.account_id);
                const a = accountById.get(m.account_id);
                const personal = c ? periodTotals?.get(c.id) : undefined;
                const pending =
                  !!p &&
                  (personal?.allocation_pending ??
                    a?.allocation_pending ??
                    true);
                const matchedCycle = c && a?.cycle?.id === c.id;
                const share = m.renewal_excluded
                  ? "已选择删除，不续费"
                  : !c
                    ? "下期生效"
                    : pending
                      ? "待账单拆分"
                      : !matchedCycle || a?.data_error
                        ? "—"
                        : money(personal?.amount_fen ?? a?.mine?.amount_fen ?? 0);
                const multiplier = matchedCycle
                  ? a?.display?.cost_multiplier
                  : null;
                return (
                  <div key={m.account_id}>
                    <div>
                      <strong>{a?.name || m.name}</strong>
                      <small>
                        {p ? "个人预计分摊" : "个人分摊"} ·{" "}
                        <span className="amount">{share}</span>
                      </small>
                    </div>
                    <div className="vendor-member-stats">
                      <small>原始消费</small>
                      <span className="amount">
                        {matchedCycle && a?.total_consumption != null
                          ? consumption(a.total_consumption)
                          : "—"}
                      </span>
                    </div>
                    <div className="vendor-member-stats">
                      <small>{p ? "预估倍率" : "结算倍率"}</small>
                      <span className="amount">
                        {multiplier ? `${multiplier}×` : "—"}
                      </span>
                    </div>
                    {c && (
                      <button
                        className="text-button"
                        onClick={() => onDetail(c.id)}
                      >
                        明细
                      </button>
                    )}
                  </div>
                );
              })}
            </div>
            {admin && (
              <div className="row-actions vendor-actions">
                <button
                  className="text-button"
                  onClick={() => onManage(v.id)}
                >
                  管理账号组
                </button>
                {!!last && (
                  <button
                    className="text-button"
                    onClick={() => onManage(v.id, "add")}
                  >
                    添加账号
                  </button>
                )}
                {p ? (
                  <>
                    <button
                      className="text-button"
                      onClick={() => onManage(v.id, "edit")}
                    >
                      修改组成本
                    </button>
                    <button
                      className="text-button primary-text"
                      onClick={() => onSettle(p.members?.map((c) => c.id) || [])}
                    >
                      整组结算
                    </button>
                  </>
                ) : (
                  !!last && (
                    <button
                      className="text-button primary-text"
                      onClick={() => onManage(v.id, "renew")}
                    >
                      整组续费
                    </button>
                  )
                )}
              </div>
            )}
          </details>
        );
      })}
    </div>
  );
});

export function VendorManager({
  vendors,
  accounts,
  catalog,
  close,
  refresh,
  initialVendorId,
  initialAction,
}: {
  vendors: Vendor[];
  accounts: Account[];
  catalog: Catalog;
  close: () => void;
  refresh: () => Promise<void>;
  initialVendorId?: number;
  initialAction?: GroupAction;
}) {
  const initial =
    initialAction === "create"
      ? undefined
      : vendors.find((v) => v.id === initialVendorId && !v.archived_at);
  const initialPeriod =
    initial && (currentPeriod(initial) || initial.periods[0]);
  const [editing, setEditing] = useState<{
    vendor?: Vendor;
    period?: VendorPeriod;
    action: GroupAction;
  } | null>(() =>
    initialAction === "create"
      ? { action: "create" }
      : initialAction && initial
        ? {
            vendor: initial,
            period: currentPeriod(initial),
            action: initialAction,
          }
        : null,
  );
  const [name, setName] = useState("");
  const [cost, setCost] = useState(
    costInput(initialPeriod?.cost_fen ?? initial?.cost_fen ?? 0),
  );
  const [creditor, setCreditor] = useState(
    initialPeriod?.creditor_id ||
      initial?.creditor_id ||
      catalog.users[0]?.id ||
      0,
  );
  const [start, setStart] = useState(inputDate(initialPeriod?.start));
  const [originalStart, setOriginalStart] = useState(
    initialPeriod?.start || "",
  );
  const [mode, setMode] = useState(initialPeriod?.start_mode || "exact");
  const [selected, setSelected] = useState<number[]>([]);
  const [search, setSearch] = useState("");
  const [dirty, setDirty] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [voidCandidate, setVoidCandidate] = useState<VendorPeriod | null>(null);
  const [archiveCandidate, setArchiveCandidate] = useState<Vendor | null>(null);
  const action = editing?.action;
  const period = editing?.period;
  const activeVendors = vendors.filter(
    (v) => !v.archived_at && (!initialVendorId || v.id === initialVendorId),
  );
  const selectedSet = new Set(selected);
  const accountById = new Map(accounts.map((a) => [a.id, a]));
  const searchQuery = search.trim().toLowerCase();
  const available = groupCandidates(accounts).filter(
    (a) =>
      !searchQuery ||
      `${a.name} ${a.id}`.toLowerCase().includes(searchQuery),
  );
  const allAvailableSelected =
    available.length > 0 && available.every((a) => selectedSet.has(a.id));

  function edit(
    v: Vendor,
    nextAction: Exclude<GroupAction, "create"> = "edit",
    p?: VendorPeriod,
  ) {
    const current = p || currentPeriod(v);
    const last = current || v.periods[0];
    setEditing({ vendor: v, period: current, action: nextAction });
    setCost(costInput(last?.cost_fen ?? v.cost_fen));
    setCreditor(last?.creditor_id || v.creditor_id || catalog.users[0]?.id || 0);
    setOriginalStart(current?.start || "");
    setStart(inputDate(current?.start));
    setMode(current?.start_mode || "exact");
    setSelected([]);
    setSearch("");
    setDirty(false);
    setError("");
  }

  async function save(e: React.FormEvent) {
    e.preventDefault();
    if (action !== "add" && !amountPattern.test(cost)) {
      setError("金额最多保留两位小数");
      return;
    }
    if ((action === "create" || action === "add") && !selected.length) {
      setError("请选择待配置账号");
      return;
    }
    setBusy(true);
    setError("");
    try {
      const v = editing?.vendor;
      if (action === "create") {
        await api("/vendors", "POST", {
          name,
          cost,
          creditor_id: creditor,
          start: fromInput(start),
          start_mode: mode,
          account_ids: selected,
        });
      } else if (action === "add" && v) {
        await api(`/vendors/${v.id}/members`, "POST", {
          version: v.version,
          period_version: period?.end ? null : (period?.version ?? null),
          account_ids: selected,
        });
      } else if (action === "renew" && v && v.periods[0]) {
        await api(`/vendors/${v.id}/renew`, "POST", {
          version: v.version,
          period_version: v.periods[0].version,
          cost,
          creditor_id: creditor,
        });
      } else if (action === "edit" && period) {
        await api(`/vendor-periods/${period.id}`, "PATCH", {
          version: period.version,
          cost,
          creditor_id: creditor,
          start:
            originalStart && start === inputDate(originalStart)
              ? originalStart
              : fromInput(start),
          start_mode: mode,
          members: period.members?.map((c) => ({
            cycle_id: c.id,
            version: c.version,
          })),
        });
      } else {
        throw new Error(
          action === "edit"
            ? "当前没有开放账期，请使用整组续费入口"
            : "账号组状态已变化，请刷新重试",
        );
      }
      await refresh();
      close();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function archive(v: Vendor) {
    setBusy(true);
    setError("");
    try {
      await api(`/vendors/${v.id}/archive`, "POST", { version: v.version });
      await refresh();
      setArchiveCandidate(null);
      if (initialVendorId === v.id) close();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function voidPeriod(p: VendorPeriod) {
    setBusy(true);
    setError("");
    try {
      await api(`/vendor-periods/${p.id}/void`, "POST", { version: p.version });
      await refresh();
      setVoidCandidate(null);
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }

  const title =
    action === "create"
      ? "新建账号组"
      : action === "add"
        ? "添加账号"
        : action === "renew"
          ? "整组续费"
          : action === "edit"
            ? "整组配置"
            : "账号组管理";

  return (
    <Modal
      title={title}
      wide
      busy={busy}
      dirty={dirty || selected.length > 0}
      close={close}
    >
      <div className="form">
        {!editing && <FormError error={error} />}
        {voidCandidate && (
          <section className="vendor-confirm-panel">
            <strong>作废 {voidCandidate.name} 的整组结算？</strong>
            <div className="row-actions">
              <button
                type="button"
                className="button"
                disabled={busy}
                onClick={() => setVoidCandidate(null)}
              >
                取消
              </button>
              <button
                type="button"
                className="button danger"
                disabled={busy}
                onClick={() => voidPeriod(voidCandidate)}
              >
                确认整组作废
              </button>
            </div>
          </section>
        )}
        {archiveCandidate && (
          <section className="vendor-confirm-panel">
            <strong>归档 {archiveCandidate.name}？</strong>
            <p>
              {archiveCandidate.current_members
                ?.filter((a) => !a.account_deleted)
                .map((a) => accountById.get(a.account_id)?.name || a.name)
                .join("、") || "无存续成员"}
            </p>
            <div className="row-actions">
              <button
                type="button"
                className="button"
                disabled={busy}
                onClick={() => setArchiveCandidate(null)}
              >
                取消
              </button>
              <button
                type="button"
                className="button danger"
                disabled={busy}
                onClick={() => archive(archiveCandidate)}
              >
                确认归档
              </button>
            </div>
          </section>
        )}
        {!editing ? (
          <>
            {activeVendors.map((v) => {
              const p = currentPeriod(v);
              return (
                <section className="allocation" key={v.id}>
                  <div className="allocation-head">
                    <div>
                      <strong>{v.name}</strong>
                    </div>
                    <strong className="amount">
                      {money(
                        p?.cost_fen ?? v.periods[0]?.cost_fen ?? v.cost_fen,
                      )}
                    </strong>
                  </div>
                  <div className="row-actions">
                    {!!v.periods.length && (
                      <button
                        className="text-button"
                        onClick={() => edit(v, "add")}
                      >
                        添加账号
                      </button>
                    )}
                    {!v.periods.some((item) => item.status === "open") && (
                      <>
                        {!!v.periods.length && (
                          <button
                            className="text-button"
                            onClick={() => edit(v, "renew")}
                          >
                            整组续费
                          </button>
                        )}
                        <button
                          className="text-button"
                          disabled={busy}
                          onClick={() => setArchiveCandidate(v)}
                        >
                          归档
                        </button>
                      </>
                    )}
                  </div>
                  {v.periods.map((item) => (
                    <div className="vendor-period-row" key={item.id}>
                      <span>
                        {date(item.start)} ·{" "}
                        {item.status === "open" ? "进行中" : "已结算"} ·{" "}
                        {money(item.cost_fen)}
                      </span>
                      {item.status === "open" ? (
                        <button
                          className="text-button"
                          onClick={() => edit(v, "edit", item)}
                        >
                          整组配置
                        </button>
                      ) : (
                        <button
                          className="text-button"
                          disabled={busy}
                          onClick={() => setVoidCandidate(item)}
                        >
                          整组作废
                        </button>
                      )}
                    </div>
                  ))}
                </section>
              );
            })}
            {!activeVendors.length && (
              <p className="field-hint">暂无可管理的账号组</p>
            )}
          </>
        ) : (
          <form onSubmit={save}>
            {action === "create" && (
              <label>
                账号组名称
                <input
                  required
                  maxLength={120}
                  value={name}
                  onChange={(e) => {
                    setDirty(true);
                    setName(e.target.value);
                  }}
                />
              </label>
            )}
            {editing.vendor && (
              <strong className="vendor-edit-title">
                {editing.vendor.name}
              </strong>
            )}
            {action !== "add" && (
              <div className="form-columns">
                <label>
                  {action === "renew"
                    ? "下期准确总成本（元）"
                    : "本期准确总成本（元）"}
                  <input
                    required
                    inputMode="decimal"
                    placeholder="0.00"
                    value={cost}
                    onChange={(e) => {
                      setDirty(true);
                      setCost(e.target.value);
                    }}
                    onBlur={() =>
                      amountPattern.test(cost) &&
                      setCost(Number(cost).toFixed(2))
                    }
                  />
                </label>
                <label>
                  统一垫付人
                  <Select
                    value={creditor}
                    onChange={(e) => {
                      setDirty(true);
                      setCreditor(Number(e.target.value));
                    }}
                  >
                    {catalog.users.map((u) => (
                      <option key={u.id} value={u.id}>
                        {u.name}
                      </option>
                    ))}
                  </Select>
                </label>
              </div>
            )}
            {(action === "create" || action === "edit") && (
              <div className="form-columns">
                <label>
                  共同起点（北京时间）
                  <input
                    required
                    type="datetime-local"
                    step="1"
                    value={start}
                    onChange={(e) => {
                      setDirty(true);
                      setStart(e.target.value);
                    }}
                  />
                </label>
                <label>
                  起点方式
                  <Select
                    value={mode}
                    onChange={(e) => {
                      setDirty(true);
                      setMode(e.target.value as typeof mode);
                    }}
                  >
                    <option value="exact">准确时间</option>
                    <option value="minute_estimate">按分钟估算</option>
                    {mode === "date_estimate" && (
                      <option value="date_estimate">按日期估算</option>
                    )}
                  </Select>
                </label>
              </div>
            )}
            {(action === "create" || action === "add") && (
              <fieldset className="member-picker">
                <legend className="picker-head">
                  <span>待配置账号 · 已选 {selected.length}</span>
                  {!!available.length && (
                    <span className="picker-actions">
                      <button
                        type="button"
                        className="text-button"
                        disabled={busy || allAvailableSelected}
                        onClick={() =>
                          setSelected((prev) => [
                            ...new Set([...prev, ...available.map((a) => a.id)]),
                          ])
                        }
                      >
                        全选
                      </button>
                      <button
                        type="button"
                        className="text-button"
                        disabled={busy || !selected.length}
                        onClick={() => setSelected([])}
                      >
                        清空
                      </button>
                    </span>
                  )}
                </legend>
                <input
                  type="search"
                  aria-label="搜索待配置账号"
                  placeholder="搜索待配置账号"
                  value={search}
                  onChange={(e) => setSearch(e.target.value)}
                />
                <div className="group-candidate-list">
                  {available.map((a) => (
                    <label className="checkline" key={a.id}>
                      <input
                        type="checkbox"
                        checked={selectedSet.has(a.id)}
                        onChange={(e) =>
                          setSelected((prev) =>
                            e.target.checked
                              ? [...prev, a.id]
                              : prev.filter((id) => id !== a.id),
                          )
                        }
                      />
                      {a.name}
                    </label>
                  ))}
                  {!available.length && (
                    <p className="field-hint">暂无可选的待配置账号</p>
                  )}
                </div>
              </fieldset>
            )}
            {action === "add" && !period && (
              <p className="field-hint">
                新增成员从下一期生效，已结算账期保持不变。
              </p>
            )}
            {action === "edit" && (
              <div className="group-member-names">
                {period?.members?.map((c) => (
                  <span className="muted" key={c.id}>
                    {c.current_name || c.name}
                    {c.account_deleted ? " · 已删除，保留本期账务" : ""}
                  </span>
                ))}
              </div>
            )}
            <FormError error={error} />
            <footer>
              <button
                type="button"
                className="button"
                disabled={busy}
                onClick={close}
              >
                取消
              </button>
              <button className="button primary" disabled={busy}>
                {busy
                  ? "保存中…"
                  : action === "renew"
                    ? "确认整组续费"
                    : "保存"}
              </button>
            </footer>
          </form>
        )}
      </div>
    </Modal>
  );
}

export function VendorBillPanel({
  period,
  cycles,
  end,
  onConfirmed,
  onDraftChange,
}: {
  period: VendorPeriod;
  cycles: Cycle[];
  end: string;
  onConfirmed: () => Promise<void>;
  onDraftChange?: (dirty: boolean) => void;
}) {
  const [confirmedLocally, setConfirmedLocally] = useState(false);
  const startConfirmed = confirmedLocally || Boolean(period.start_confirmed);
  const [open, setOpen] = useState(
    !startConfirmed || !!period.bill_import_id || !!period.manual_basis,
  );
  const [csv, setCsv] = useState("");
  const [fileName, setFileName] = useState("");
  const [preview, setPreview] = useState<VendorBillPreview | null>(null);
  const [previewedKey, setPreviewedKey] = useState("");
  const [ambiguous, setAmbiguous] = useState<LocalUnmatched[]>([]);
  const [busy, setBusy] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const [error, setError] = useState("");
  const [start, setStart] = useState(inputDate(period.start));
  const seq = useRef(0);
  const reads = useRef(0);
  const confirmingRef = useRef(false);
  const mounted = useRef(true);
  const csvInput = useRef<HTMLInputElement>(null);
  const manual = useManualBilling(period.manual_basis);
  const [committedBasis, setCommittedBasis] = useState(() =>
    canonicalManualBasis(period.manual_basis),
  );

  useEffect(() => {
    if (!startConfirmed || period.bill_import_id || period.manual_basis) {
      setOpen(true);
    }
  }, [startConfirmed, period.bill_import_id, period.manual_basis]);

  useEffect(() => {
    if (period.manual_basis && !manual.touched.current) {
      setCommittedBasis(canonicalManualBasis(period.manual_basis));
    }
  }, [period.manual_basis]);

  const hasDraft =
    preview !== null ||
    csv.trim() !== "" ||
    canonicalManualBasis(manual.basis) !== committedBasis;
  const draftCallback = useRef(onDraftChange);
  draftCallback.current = onDraftChange;
  useEffect(() => {
    draftCallback.current?.(hasDraft);
  }, [hasDraft]);
  useEffect(() => () => draftCallback.current?.(false), []);

  useEffect(() => {
    setConfirmedLocally(false);
  }, [period.id]);

  function invalidate() {
    if (confirmingRef.current) return;
    ++seq.current;
    setPreview(null);
    setPreviewedKey("");
    setBusy(false);
  }

  const prevEnd = useRef(end);
  useEffect(() => {
    invalidate();
    setAmbiguous([]);
    if (prevEnd.current !== end) {
      prevEnd.current = end;
      manual.resetSelection();
    }
  }, [end, period.id, period.version]);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      ++seq.current;
      ++reads.current;
    };
  }, []);

  async function inspect(
    existing = false,
    override?: { csv: string; fileName: string },
  ) {
    if (confirmingRef.current) return;
    if (!startConfirmed) {
      setError("请先确认共同起点后再匹配账单");
      return;
    }
    if (!manual.valid) {
      setError("倍率须为非负数，最多六位小数");
      return;
    }
    const nextCsv = override ? override.csv : csv;
    const nextFileName = override ? override.fileName : fileName;
    const requestKey = JSON.stringify([
      period.version,
      end,
      existing,
      manual.source,
      canonicalManualBasis(manual.basis),
      nextFileName,
      nextCsv,
    ]);
    if (preview && previewedKey === requestKey) return;
    const token = ++seq.current;
    setBusy(true);
    setError("");
    try {
      const p = await api<VendorBillPreview>(
        `/vendor-periods/${period.id}/bill-previews`,
        "POST",
        {
          version: period.version,
          end,
          ...(manual.source === "local_only"
            ? {}
            : existing
              ? { import_id: period.bill_import_id }
              : { csv: nextCsv, file_name: nextFileName }),
          ...(manual.basis ? { manual_basis: manual.basis } : {}),
        },
      );
      if (token !== seq.current) return;
      setPreview(p);
      setPreviewedKey(requestKey);
      setAmbiguous(
        p.local_unmatched?.filter((r) => r.reason === "ambiguous") || [],
      );
    } catch (e) {
      if (token === seq.current) {
        setPreview(null);
        setError((e as Error).message);
      }
    } finally {
      if (token === seq.current) setBusy(false);
    }
  }

  async function confirm() {
    if (!preview || confirmingRef.current) return;
    ++seq.current;
    confirmingRef.current = true;
    setConfirming(true);
    setBusy(true);
    setError("");
    try {
      await api(`/vendor-periods/${period.id}/bill-confirm`, "POST", {
        version: period.version,
        preview_id: preview.id,
      });
      if (mounted.current) {
        setCommittedBasis(canonicalManualBasis(manual.basis));
        setCsv("");
        setFileName("");
        if (csvInput.current) csvInput.current.value = "";
        setPreview(null);
        setAmbiguous([]);
        await onConfirmed();
      }
    } catch (e) {
      if (mounted.current) setError((e as Error).message);
    } finally {
      confirmingRef.current = false;
      if (mounted.current) {
        setConfirming(false);
        setBusy(false);
      }
    }
  }

  async function useLocalConsumption() {
    if (confirmingRef.current) return;
    invalidate();
    ++reads.current;
    if (!period.bill_import_id && !period.manual_basis) {
      setCsv("");
      setFileName("");
      if (csvInput.current) csvInput.current.value = "";
      manual.reset();
      setCommittedBasis("");
      setAmbiguous([]);
      setError("");
      return;
    }
    ++seq.current;
    confirmingRef.current = true;
    setConfirming(true);
    setBusy(true);
    setError("");
    try {
      await api(`/vendor-periods/${period.id}`, "PATCH", {
        version: period.version,
        cost: costInput(period.cost_fen),
        creditor_id: period.creditor_id,
        start: period.start,
        start_mode: period.start_mode || "exact",
        cost_source: "manual",
        members: cycles.map((c) => ({ cycle_id: c.id, version: c.version })),
      });
      if (mounted.current) {
        setCsv("");
        setFileName("");
        if (csvInput.current) csvInput.current.value = "";
        manual.reset();
        setCommittedBasis("");
        setAmbiguous([]);
        await onConfirmed();
      }
    } catch (e) {
      if (mounted.current) setError((e as Error).message);
    } finally {
      confirmingRef.current = false;
      if (mounted.current) {
        setConfirming(false);
        setBusy(false);
      }
    }
  }

  async function confirmStart() {
    if (confirmingRef.current) return;
    let startIso: string;
    try {
      startIso =
        start === inputDate(period.start) ? period.start : fromInput(start);
    } catch (e) {
      setError((e as Error).message);
      return;
    }
    ++seq.current;
    confirmingRef.current = true;
    setConfirming(true);
    setBusy(true);
    setError("");
    try {
      await api(`/vendor-periods/${period.id}/start-confirm`, "POST", {
        version: period.version,
        start: startIso,
        members: cycles.map((c) => ({ cycle_id: c.id, version: c.version })),
      });
      if (mounted.current) {
        setConfirmedLocally(true);
        await onConfirmed();
      }
    } catch (e) {
      if (mounted.current) setError((e as Error).message);
    } finally {
      confirmingRef.current = false;
      if (mounted.current) {
        setConfirming(false);
        setBusy(false);
      }
    }
  }

  return (
    <details
      className="bill-import vendor-bill"
      open={open}
      onToggle={(e) => setOpen(e.currentTarget.open)}
    >
      <summary className="bill-import-summary">
        <div>
          <strong>{period.name} · 上游账单 / 补计（可选）</strong>
          <span>
            {period.bill_import_id || period.manual_basis
              ? "已设账单依据"
              : "默认按本地消费分摊"}{" "}
            · {money(period.cost_fen)}
          </span>
        </div>
        <ChevronDown size={16} />
      </summary>
      {!startConfirmed && (
        <div className="start-confirm">
          <label>
            确认共同起点
            <input
              type="datetime-local"
              step="1"
              disabled={busy}
              value={start}
              onChange={(e) => setStart(e.target.value)}
            />
          </label>
          <button
            type="button"
            className="button primary"
            disabled={busy}
            onClick={confirmStart}
          >
            确认起点
          </button>
        </div>
      )}
      <button
        type="button"
        className="button"
        disabled={
          busy || (!period.bill_import_id && !period.manual_basis && !hasDraft)
        }
        onClick={useLocalConsumption}
      >
        按本地消费比例分摊
      </button>
      <ManualBillingEditor
        disabled={confirming || (busy && !!preview)}
        manual={manual}
        accounts={cycles}
        summary={preview?.manual_summary}
        ambiguous={ambiguous}
        onResetAmbiguous={() => setAmbiguous([])}
        changed={invalidate}
      />
      {manual.source !== "local_only" && (
        <label>
          CSV 文件
          <input
            ref={csvInput}
            type="file"
            accept=".csv,text/csv"
            disabled={busy}
            onChange={async (e) => {
              const r = await readCsvFile(e.target.files?.[0], reads, () => {
                invalidate();
                setAmbiguous([]);
              });
              if (r.status === "empty") {
                setCsv("");
                setFileName("");
              } else if (r.status === "too_large") {
                setError(r.error);
              } else if (r.status === "ok") {
                setCsv(r.content);
                setFileName(r.name);
                if (startConfirmed && manual.valid && end) {
                  void inspect(false, { csv: r.content, fileName: r.name });
                }
              }
            }}
          />
        </label>
      )}
      <div className="start-actions">
        <button
          type="button"
          className="button"
          disabled={
            busy ||
            !startConfirmed ||
            !manual.valid ||
            (manual.source !== "local_only" && !csv.trim()) ||
            !end
          }
          onClick={() => void inspect()}
        >
          {busy ? "处理中…" : "账单预览"}
        </button>
        {manual.source !== "local_only" && !!period.bill_import_id && (
          <button
            type="button"
            className="button"
            disabled={busy || !startConfirmed || !manual.valid || !end}
            onClick={() => void inspect(true)}
          >
            沿用已导入账单
          </button>
        )}
      </div>
      {preview && (
        <div className="bill-stats">
          <div>
            <span>组准确成本</span>
            <b>{money(preview.cost_fen)}</b>
          </div>
          <div>
            <span>账单总额</span>
            <b>
              {preview.bill_total_fen == null
                ? "未提供"
                : money(preview.bill_total_fen)}
            </b>
          </div>
          {preview.bill_total_fen != null && (
            <div>
              <span>差额</span>
              <b>
                {preview.difference_amount &&
                Number(preview.difference_amount) !== 0 &&
                Math.abs(Number(preview.difference_amount)) < 0.005
                  ? "差异不足 ¥0.01"
                  : money(preview.cost_fen - preview.bill_total_fen)}
              </b>
            </div>
          )}
          {preview.manual_summary && (
            <div>
              <span>手动补计权重</span>
              <b>{billedMoney(preview.manual_summary.amount)}</b>
            </div>
          )}
          <div>
            <span>未匹配上游</span>
            <b>
              {preview.unmatched_count} 条 ·{" "}
              {billedMoney(preview.unmatched_amount)}
            </b>
          </div>
          <p className="field-hint">
            {preview.basis === "manual_supplement"
              ? "按已匹配扣费与手动补计权重拆分，组总成本不变。"
              : preview.basis === "local_consumption"
                ? "无正金额匹配，按各账号本地原始消费分摊。"
                : "未匹配费用按各账号已匹配上游扣费比例分摊。"}
          </p>
          {preview.coverage_warnings.map((g) => (
            <FormError key={g.account_id} error={g.warning} />
          ))}
          {preview.accounts.map((a) => (
            <div key={a.account_id}>
              <span>{a.name}</span>
              <b className="amount">
                {a.amount_fen == null ? "—" : money(a.amount_fen)}
              </b>
            </div>
          ))}
          {!!preview.outside_count && (
            <div>
              <span>范围外（已自动排除）</span>
              <b>
                {preview.outside_count} 条 ·{" "}
                {billedMoney(preview.outside_amount)}
              </b>
            </div>
          )}
          {(preview.unmatched_count > 0 ||
            preview.outside_count > 0 ||
            !!preview.local_unmatched?.length) && (
            <button
              type="button"
              className="text-button"
              disabled={busy}
              onClick={() =>
                void exportUnmatchedCsv(
                  `/vendor-periods/${period.id}/bill-previews/${preview.id}/unmatched.csv`,
                  "账号组未匹配账单.csv",
                  seq,
                  setBusy,
                  setError,
                )
              }
            >
              导出未匹配明细
            </button>
          )}
          {!preview.can_confirm && (
            <FormError
              error={
                preview.manual_basis
                  ? "请确认本地消费覆盖及正金额分摊依据"
                  : "没有正金额匹配或本地消费依据，无法分摊"
              }
            />
          )}
          <button
            type="button"
            className="button primary"
            disabled={busy || !preview.can_confirm || !startConfirmed}
            onClick={confirm}
          >
            确认分摊依据
          </button>
        </div>
      )}
      <FormError error={error} />
    </details>
  );
}
