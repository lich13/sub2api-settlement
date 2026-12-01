import {
  ArrowUpRight,
  CircleAlert,
  CircleCheck,
  Clock3,
  ReceiptText,
  X,
} from "./Icons";
import { billedMoney, consumption, date, money } from "./format";
import type { Calculation, ExpenseCalculation, Share } from "./types";

const statusName: Record<string, string> = {
  pending: "待付款",
  submitted: "待管理员处理",
  paid: "已结清",
  void: "已作废",
  open: "进行中",
  settled: "已结算",
};
const statusIcons: Record<string, typeof Clock3> = {
  pending: Clock3,
  submitted: ArrowUpRight,
  paid: CircleCheck,
  void: X,
  open: Clock3,
  settled: CircleCheck,
};

export function Status({ value, label }: { value: string; label?: string }) {
  const Icon = statusIcons[value] || Clock3;
  return (
    <span className={"status " + value}>
      <Icon size={12} />
      {label || statusName[value] || value}
    </span>
  );
}

export function Empty({ text }: { text: string }) {
  return (
    <div className="empty">
      <ReceiptText size={30} strokeWidth={1.3} />
      <span>{text}</span>
    </div>
  );
}

export function FormError({ error }: { error: string }) {
  return error ? (
    <div className="form-error" role="alert">
      <CircleAlert size={16} />
      {error}
    </div>
  ) : null;
}

export function SkeletonTable({ rows = 4 }: { rows?: number }) {
  return (
    <div className="skeleton-shell" role="status" aria-label="正在加载">
      {Array.from({ length: rows }, (_, i) => (
        <div className="skeleton-row" key={i}>
          <span className="skeleton-bar w-lg" />
          <span className="skeleton-bar w-sm" />
          <span className="skeleton-bar w-md" />
          <span className="skeleton-bar w-sm" />
        </div>
      ))}
    </div>
  );
}

export function SkeletonCards({ count = 2 }: { count?: number }) {
  return (
    <div className="skeleton-grid" role="status" aria-label="正在加载">
      {Array.from({ length: count }, (_, i) => (
        <div className="skeleton-card" key={i}>
          <span className="skeleton-bar w-md" />
          <span className="skeleton-bar w-lg" />
          <span className="skeleton-bar w-sm" />
        </div>
      ))}
    </div>
  );
}

export function SkeletonList({ rows = 3 }: { rows?: number }) {
  return (
    <div className="skeleton-shell" role="status" aria-label="正在加载">
      {Array.from({ length: rows }, (_, i) => (
        <div className="skeleton-row" key={i}>
          <span className="skeleton-bar w-lg" />
          <span className="skeleton-bar w-sm" />
        </div>
      ))}
    </div>
  );
}

function isExpenseCalculation(
  value: Calculation | ExpenseCalculation,
): value is ExpenseCalculation {
  return "source_type" in value && value.source_type === "fixed_expense";
}

export function Allocation({
  value,
  busy = false,
}: {
  value: Calculation | ExpenseCalculation;
  busy?: boolean;
}) {
  const expense = isExpenseCalculation(value) ? value : null;
  const calc = expense ? null : (value as Calculation);
  const title = expense ? expense.expense.name : calc!.cycle.name;
  const amount = expense
    ? expense.expense.cost_fen
    : (calc!.bill?.billable_cost_fen ?? calc!.cycle.cost_fen);
  const period = expense
    ? expense.expense.incurred_on
    : `${date(calc!.cycle.start)} — ${date(calc!.end)}`;
  return (
    <section
      className={"allocation" + (busy ? " is-updating" : "")}
      aria-busy={busy || undefined}
    >
      <div className="allocation-head">
        <div>
          <strong>{title}</strong>
          <span>{period}</span>
        </div>
        <strong className="amount">
          {calc?.allocation_pending ? "待账单拆分" : money(amount)}
        </strong>
      </div>
      {calc && (
        <div className="detail-facts">
          <span>
            周期总消费 <b>{consumption(calc.total_consumption)}</b>
          </span>
          <span>
            调用 <b>{calc.record_count.toLocaleString()}</b>
          </span>
          <span title="本次计费（元）÷ 周期原始总消费">
            {calc.display?.settled ? "结算倍率" : "预估倍率"}{" "}
            <b>
              {calc.display?.cost_multiplier != null
                ? `${calc.display.cost_multiplier}×`
                : "—"}
            </b>
          </span>
        </div>
      )}
      {calc?.bill && !calc.vendor_period && (
        <div className="detail-facts">
          <span>
            {calc.bill.allocation_mode === "matched_only"
              ? "精准匹配"
              : "上游扣费分摊"}
          </span>
          <span>
            上游总扣费{" "}
            <b>
              {calc.bill.manual_summary?.source === "local_only"
                ? "未提供"
                : money(
                    calc.bill.upstream_total_fen ?? calc.cycle.cost_fen,
                  )}
            </b>
          </span>
          {calc.bill.manual_summary && (
            <span>
              手动补计 <b>{billedMoney(calc.bill.manual_summary.amount)}</b>
            </span>
          )}
          <span>
            本次计费 <b>{money(amount)}</b>
          </span>
          <span>
            已匹配 <b>{calc.bill.matched_count} 条</b>
          </span>
          <span>
            {calc.bill.allocation_mode === "matched_only"
              ? "未匹配不计费"
              : "未匹配"}{" "}
            <b>
              {calc.bill.unmatched_count} 条 ·{" "}
              {billedMoney(calc.bill.unmatched_amount)}
            </b>
          </span>
        </div>
      )}
      <AllocationRows allocations={value.allocations} />
    </section>
  );
}

export function AllocationRows({ allocations }: { allocations?: Share[] }) {
  const visible = (allocations || []).filter(
    (a) => a.amount_fen !== 0 || Number(a.share) !== 0,
  );
  if (!visible.length) return null;
  return (
    <div className="allocation-list">
      {visible.map((a) => (
        <div key={a.user_id}>
          <span>
            {a.user_name}
            {a.self_covered && <small className="self">自行承担</small>}
          </span>
          <span>{(Number(a.share) * 100).toFixed(2)}%</span>
          <b className="amount">{money(a.amount_fen)}</b>
        </div>
      ))}
    </div>
  );
}
