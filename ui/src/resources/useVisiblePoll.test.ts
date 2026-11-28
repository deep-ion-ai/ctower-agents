import { act, renderHook } from "@testing-library/react";
import { useVisiblePoll } from "./useVisiblePoll";

let visibility: DocumentVisibilityState = "visible";

beforeEach(() => {
  vi.useFakeTimers();
  visibility = "visible";
  vi.spyOn(document, "visibilityState", "get").mockImplementation(() => visibility);
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

const setVisibility = (v: DocumentVisibilityState) => {
  visibility = v;
  act(() => {
    document.dispatchEvent(new Event("visibilitychange"));
  });
};

test("lê ao montar e a cada intervalo; para fora de vista e relê ao voltar", () => {
  const tick = vi.fn();
  const { unmount } = renderHook(() => useVisiblePoll(tick, 5000));
  expect(tick).toHaveBeenCalledTimes(1);
  act(() => vi.advanceTimersByTime(10_000));
  expect(tick).toHaveBeenCalledTimes(3);

  setVisibility("hidden");
  act(() => vi.advanceTimersByTime(30_000));
  expect(tick).toHaveBeenCalledTimes(3);

  setVisibility("visible");
  expect(tick).toHaveBeenCalledTimes(4);
  act(() => vi.advanceTimersByTime(5000));
  expect(tick).toHaveBeenCalledTimes(5);

  // Desmontar (trocar de aba ou de seção) para.
  unmount();
  act(() => vi.advanceTimersByTime(30_000));
  expect(tick).toHaveBeenCalledTimes(5);
});

test("montada fora de vista não lê; desligada não lê", () => {
  visibility = "hidden";
  const tick = vi.fn();
  renderHook(() => useVisiblePoll(tick, 5000));
  act(() => vi.advanceTimersByTime(20_000));
  expect(tick).not.toHaveBeenCalled();

  visibility = "visible";
  const off = vi.fn();
  renderHook(() => useVisiblePoll(off, 5000, false));
  act(() => vi.advanceTimersByTime(20_000));
  expect(off).not.toHaveBeenCalled();
});
