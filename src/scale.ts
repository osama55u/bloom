/** Settings keys for a window's own scale. Unset means it follows `bloom-scale`. */
export const NOTCH_SCALE_KEY = "bloom-notch-scale";
export const DOCK_SCALE_KEY = "bloom-dock-scale";

export const MIN_SCALE = 0.8;
export const MAX_SCALE = 1.3;

/** A positive, finite scale from a stored or synced setting value, else null. */
export function parseScopedScale(value: unknown): number | null {
	const scale =
		typeof value === "number" ? value : typeof value === "string" ? parseFloat(value) : NaN;
	return Number.isFinite(scale) && scale > 0 ? scale : null;
}

/** The scale stored in localStorage under `key`, or null when unset. */
export function readScopedScale(key: string): number | null {
	return parseScopedScale(localStorage.getItem(key));
}
