import { useEffect, useRef } from "react";

/**
 * Roda `tick` já ao montar e depois a cada `ms`, só enquanto a janela (ou a
 * aba do navegador) está visível: ao sair de vista o intervalo para, e ao
 * voltar lê de novo na hora. Só a aba ativa do app é montada, então
 * desmontar (trocar de aba ou de seção) também para. Com `enabled` falso,
 * não roda.
 *
 * `tick` pode mudar a cada render: vale sempre o último, sem reiniciar o
 * intervalo.
 */
export function useVisiblePoll(tick: () => void, ms: number, enabled = true): void {
  const ref = useRef(tick);
  ref.current = tick;
  useEffect(() => {
    if (!enabled) return;
    let timer: ReturnType<typeof setInterval> | null = null;
    const start = () => {
      if (timer !== null) return;
      ref.current();
      timer = setInterval(() => ref.current(), ms);
    };
    const stop = () => {
      if (timer !== null) clearInterval(timer);
      timer = null;
    };
    const onVisibility = () => (document.visibilityState === "hidden" ? stop() : start());
    onVisibility();
    document.addEventListener("visibilitychange", onVisibility);
    return () => {
      stop();
      document.removeEventListener("visibilitychange", onVisibility);
    };
  }, [ms, enabled]);
}
