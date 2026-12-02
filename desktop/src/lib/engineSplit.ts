// Left/right engine values from a decoded maintenance report ("L N1" 84.5 %,
// "R N1" 84.6 %) as one row each with the difference, so engine trend reports
// read as a table. Same rules as the Airframes web app and Desktop.

export interface EngineSplitRow {
  name: string;
  left: string;
  right: string;
  difference: string;
}

interface Param {
  name: string;
  value: number;
  unit?: string;
}

const UNITS: Record<string, string> = { C: "°C", F: "°F", DEG: "°" };

const num = (n: number) => n.toLocaleString("en-US", { maximumFractionDigits: 3 });

function withUnit(value: string, unit?: string): string {
  if (!unit) return value;
  const u = UNITS[unit.toUpperCase()] ?? unit;
  return u === "%" || u === "°" ? `${value}${u}` : `${value} ${u}`;
}

function signed(n: number): string {
  if (n === 0) return "0";
  return n > 0 ? `+${num(n)}` : `−${num(Math.abs(n))}`;
}

/** The parameters of the first maintenance report anywhere in a message's detail. */
function findParams(v: unknown, depth = 0): Param[] | null {
  if (depth > 6 || typeof v !== "object" || v == null) return null;
  const o = v as Record<string, unknown>;
  if (o.app === "maintenance" && Array.isArray(o.parameters)) {
    return o.parameters.filter(
      (p): p is Param => typeof p === "object" && p != null && typeof (p as Param).name === "string" && typeof (p as Param).value === "number",
    );
  }
  for (const x of Object.values(o)) {
    const found = findParams(x, depth + 1);
    if (found) return found;
  }
  return null;
}

/** Rows for each L/R pair; empty with fewer than two pairs. */
export function engineSplit(detail: unknown): EngineSplitRow[] {
  const params = findParams(detail) ?? [];
  const byName = new Map(params.map((p) => [p.name, p]));
  const rows: EngineSplitRow[] = [];
  for (const l of params) {
    if (!l.name.startsWith("L ")) continue;
    const name = l.name.slice(2);
    const r = byName.get(`R ${name}`);
    if (!r) continue;
    const unit = l.unit ?? r.unit;
    rows.push({
      name,
      left: withUnit(num(l.value), unit),
      right: withUnit(num(r.value), unit),
      difference: withUnit(signed(Math.round((l.value - r.value) * 1000) / 1000), unit),
    });
  }
  return rows.length >= 2 ? rows : [];
}
