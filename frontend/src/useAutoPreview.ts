import { useEffect, useRef, useState } from "react";
import { api, fromInput } from "./api";
import type { Preview } from "./types";

export function useAutoPreview({
  ids,
  expenseIds,
  end,
  revision,
  paused = false,
  onResult,
}: {
  ids: number[];
  expenseIds: number[];
  end: string;
  revision: string;
  paused?: boolean;
  onResult?: (preview: Preview) => void;
}) {
  let cutoff = "";
  try {
    if (end) cutoff = fromInput(end);
  } catch {
    /* Incomplete date input. */
  }
  const key = JSON.stringify([ids, expenseIds, cutoff, revision]);
  const latestKey = useRef(key);
  latestKey.current = key;
  const [state, setState] = useState<{
    key: string;
    preview: Preview | null;
    lastPreview: Preview | null;
    error: string;
    loading: boolean;
  }>({ key: "", preview: null, lastPreview: null, error: "", loading: true });
  const [attempt, setAttempt] = useState(0);
  const stateRef = useRef(state);
  stateRef.current = state;
  const completedAttempt = useRef(-1);
  const generation = useRef(0);
  const previousEnd = useRef(end);
  const callback = useRef(onResult);
  callback.current = onResult;
  const refresh = async () => {
    ++generation.current;
    setState((s) => ({ ...s, loading: true, error: "" }));
    setAttempt((x) => x + 1);
  };
  useEffect(() => {
    const token = ++generation.current;
    let expiry: ReturnType<typeof setTimeout> | undefined;
    let expiredWhileHidden = false;
    const changedEnd = previousEnd.current !== end;
    previousEnd.current = end;
    if (paused) return;
    if (!cutoff) {
      setState((s) => ({
        key,
        preview: null,
        lastPreview: s.lastPreview,
        error: "请填写有效的结束时间",
        loading: false,
      }));
      return;
    }
    const armExpiry = (expiresAt: string) => {
      expiry = setTimeout(
        () => {
          if (token !== generation.current) return;
          if (document.hidden) {
            expiredWhileHidden = true;
          } else {
            void refresh();
          }
        },
        Math.max(0, Date.parse(expiresAt) - Date.now()),
      );
    };
    const onVisible = () => {
      if (!document.hidden && expiredWhileHidden && token === generation.current) {
        expiredWhileHidden = false;
        void refresh();
      }
    };
    const current = stateRef.current;
    if (
      current.key === key &&
      !current.loading &&
      current.preview &&
      completedAttempt.current === attempt &&
      Date.parse(current.preview.expires_at) > Date.now()
    ) {
      document.addEventListener("visibilitychange", onVisible);
      armExpiry(current.preview.expires_at);
      return () => {
        ++generation.current;
        clearTimeout(expiry);
        document.removeEventListener("visibilitychange", onVisible);
      };
    }
    setState((s) => ({
      key,
      preview: null,
      lastPreview: s.lastPreview,
      error: "",
      loading: true,
    }));
    document.addEventListener("visibilitychange", onVisible);
    const timer = setTimeout(
      async () => {
        try {
          const result = await api<Preview>("/previews", "POST", {
            ids,
            expense_ids: expenseIds,
            end: cutoff,
          });
          if (token !== generation.current || latestKey.current !== key) return;
          completedAttempt.current = attempt;
          setState({
            key,
            preview: result,
            lastPreview: result,
            error: "",
            loading: false,
          });
          callback.current?.(result);
          armExpiry(result.expires_at);
        } catch (error) {
          if (token === generation.current && latestKey.current === key) {
            setState((s) => ({
              key,
              preview: null,
              lastPreview: s.lastPreview,
              error: (error as Error).message,
              loading: false,
            }));
          }
        }
      },
      changedEnd ? 300 : 0,
    );
    return () => {
      ++generation.current;
      clearTimeout(timer);
      clearTimeout(expiry);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [key, attempt, paused]);
  const freshPreview = state.key === key && !state.loading ? state.preview : null;
  return {
    preview: freshPreview,
    lastPreview: freshPreview ?? state.lastPreview,
    stale: state.lastPreview !== null && freshPreview === null,
    loading: state.key !== key || state.loading,
    error: state.key === key ? state.error : "",
    refresh,
  };
}
