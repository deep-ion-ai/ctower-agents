import "./resources.css";
import type { ReactNode } from "react";
import { humanBytes } from "../util/bytes";
import { TONE_TEXT, pctOf, type ResourceTone } from "./resources";

/**
 * Barra de uso (disco, memória, swap, CPU): o rótulo, o texto com os
 * números e a barra preenchida até `value / max`. O tom pinta a barra e,
 * fora do normal, entra também no texto ("· aviso"), para não depender só
 * da cor.
 */
export function Meter({
  label,
  value,
  max,
  text,
  tone = "ok",
  extra,
}: {
  /** Rótulo, também o nome acessível da barra. */
  label: string;
  value: number;
  max: number;
  text: string;
  tone?: ResourceTone;
  /** Linha abaixo da barra (espaço disponível, papéis). */
  extra?: ReactNode;
}) {
  const pct = Math.min(100, Math.max(0, pctOf(value, max)));
  const toneText = TONE_TEXT[tone];
  const full = toneText ? `${text} · ${toneText}` : text;
  return (
    <div className="rs-meter" data-tone={tone}>
      <div className="rs-meter-head">
        <span className="rs-meter-label">{label}</span>
        <span className="rs-meter-text">{full}</span>
      </div>
      <div
        className="rs-meter-track"
        role="meter"
        aria-label={label}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={Math.round(pct)}
        aria-valuetext={full}
      >
        <span style={{ width: `${pct}%` }} />
      </div>
      {extra && <div className="rs-meter-extra">{extra}</div>}
    </div>
  );
}

/** Bytes para pessoas ("6,6 GB"), com o valor exato no `title`. */
export function Bytes({ value }: { value: number }) {
  return <span title={`${value.toLocaleString("pt-BR")} bytes`}>{humanBytes(value)}</span>;
}
