import { useLocalStorage } from '../hooks'
import { KINDS, newSpec, type IndKind, type IndSpec } from '../indicators'

const ORDER: IndKind[] = ['ema', 'sma', 'cross', 'macd', 'rsi', 'boll', 'vwap']

/** The indicators chosen for every price chart, kept in this browser. */
export function useIndicators(): [IndSpec[], (v: IndSpec[]) => void] {
  return useLocalStorage<IndSpec[]>('tl.indicators', [])
}

/** One row: the indicators in use with their periods, and a menu to add one. */
export function IndicatorBar({ value, onChange }: { value: IndSpec[]; onChange: (v: IndSpec[]) => void }) {
  const patch = (id: string, p: Partial<IndSpec>) => onChange(value.map(s => (s.id === id ? { ...s, ...p } : s)))
  return (
    <div className="indbar">
      <span className="dim">Indicators</span>
      {value.map(s => {
        const k = KINDS[s.kind]
        return (
          <span className="ind" key={s.id}>
            <b>{k.label}</b>
            {s.kind === 'cross' && (
              <select value={s.ma} aria-label="Average type" onChange={e => patch(s.id, { ma: e.target.value as 'ema' | 'sma' })}>
                <option value="ema">EMA</option><option value="sma">SMA</option>
              </select>)}
            {k.params.map(p => (
              <label key={p.k} title={p.label}>{p.label}
                <input type="number" min={p.step ? 0.5 : 1} step={p.step ?? 1} value={s[p.k]} aria-label={`${k.label} ${p.label}`}
                  onChange={e => { const v = Number(e.target.value); if (v > 0) patch(s.id, { [p.k]: v }) }} />
              </label>))}
            {k.cross && (
              <label title={s.kind === 'macd' ? 'Mark each crossing of MACD and its signal with a dot on the candles: green up, red down' : 'Mark each crossing with an arrow on the candles: green when the fast average crosses above, red below'}><input type="checkbox" checked={s.marks} onChange={e => patch(s.id, { marks: e.target.checked })} />marks</label>)}
            <button className="link" aria-label={`Remove ${k.label}`} onClick={() => onChange(value.filter(x => x.id !== s.id))}>×</button>
          </span>)
      })}
      <select value="" aria-label="Add an indicator" onChange={e => { if (e.target.value) onChange([...value, newSpec(e.target.value as IndKind)]) }}>
        <option value="">+ add</option>
        {ORDER.map(k => <option key={k} value={k}>{KINDS[k].label}</option>)}
      </select>
      {value.length > 0 && <button className="link" onClick={() => onChange([])}>clear</button>}
    </div>
  )
}
