export type CornerRadius = readonly [number, number];

/** "soft" eases over the full 13px flare box; "tight" is the notch's own flare. */
export type FlareShape = "soft" | "tight";

/** Default size of a tight flare: the initial value of `--flare-size` in EdgeSurface.css. */
export const TIGHT_FLARE_RADIUS = 13;

/** Default cubic handle length of a tight flare, as a share of its size
 *  (`--flare-handle`): 0.5523 would be a quarter circle; longer handles run
 *  flatter along the edge and the pill's side, a smooth corner to match the
 *  notch's bottom corners. */
export const TIGHT_FLARE_HANDLE = 0.79;

/** A tight flare as drawn: its size, which is also how far the surface reaches
 *  past the pill on each side, and its handle length as a share of the size. */
export interface TightFlare {
	size: number;
	handle: number;
}

/** Computed radii can be elliptical percentages during Motion layout projection. */
export function resolveCornerRadius(value: string, width: number, height: number): CornerRadius {
	const [horizontal = "0", vertical = horizontal] = value.trim().split(/\s+/);
	const pixels = (part: string, size: number) =>
		Math.max(0, parseFloat(part) || 0) * (part.endsWith("%") ? size / 100 : 1);
	return [pixels(horizontal, width), pixels(vertical, height)];
}

/** SVG contour, also accepted verbatim by Canvas Path2D, in untransformed pixels. */
export function edgeSurfaceContour(
	width: number,
	height: number,
	radii: readonly CornerRadius[],
	edge: "top" | "bottom",
	flares: boolean,
	flareShape: FlareShape = "soft",
	tight: TightFlare = { size: TIGHT_FLARE_RADIUS, handle: TIGHT_FLARE_HANDLE }
): string {
	const bottom = edge === "bottom";
	// How far the surface reaches past the pill on each side.
	const inset = flareShape === "tight" ? tight.size : 13;
	const left = inset;
	const right = width - inset;
	const radius = ([x, y]: CornerRadius): CornerRadius => [
		Math.min(x, (right - left) / 2),
		Math.min(y, height / 2)
	];
	const rl = radius(radii[bottom ? 0 : 2]);
	const rr = radius(radii[bottom ? 1 : 3]);
	const backLeft = radius(radii[2]);
	const backRight = radius(radii[3]);
	if (bottom && !flares && (backLeft.some((r) => r > 0) || backRight.some((r) => r > 0))) {
		return (
			`M ${left} ${backLeft[1]} A ${backLeft[0]} ${backLeft[1]} 0 0 1 ${left + backLeft[0]} 0 L ${right - backRight[0]} 0 A ${backRight[0]} ${backRight[1]} 0 0 1 ${right} ${backRight[1]}` +
			` L ${right} ${height - rr[1]} A ${rr[0]} ${rr[1]} 0 0 1 ${right - rr[0]} ${height} L ${left + rl[0]} ${height} A ${rl[0]} ${rl[1]} 0 0 1 ${left} ${height - rl[1]} Z`
		);
	}
	// Tight flares are a smooth fillet (like a laptop camera notch) that ends
	// their size down the side; soft flares ease over the whole 13px.
	const fr = tight.size;
	const k = tight.handle * fr;
	let path = !flares
		? `M ${left} 0`
		: flareShape === "tight"
			? `M ${left - fr} 0 C ${left - fr + k} 0 ${left} ${fr - k} ${left} ${fr}`
			: "M 0 0 C 10 0 13 3 13 13";
	path += ` L ${left} ${height - rl[1]} A ${rl[0]} ${rl[1]} 0 0 0 ${left + rl[0]} ${height}`;
	path += ` L ${right - rr[0]} ${height} A ${rr[0]} ${rr[1]} 0 0 0 ${right} ${height - rr[1]}`;
	path += !flares
		? ` L ${right} 0`
		: flareShape === "tight"
			? ` L ${right} ${fr} C ${right} ${fr - k} ${right + fr - k} 0 ${right + fr} 0`
			: ` L ${right} 13 C ${right} 3 ${width - 10} 0 ${width} 0`;
	return path;
}
