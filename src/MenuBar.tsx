import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { ChevronDown, EthernetPort, Search, Volume2, VolumeX, Wifi, WifiOff } from "lucide-react";
import { useTranslation } from "./i18n";
import { createRegionSender, measureElements, type RegionRect } from "./windowRegion";

/** Height of the bar itself, in CSS px (keep in sync with BAR_HEIGHT in menubar.rs). */
const BAR_HEIGHT = 30;
/** From this wallpaper brightness under the bar (0 black to 1 white) the
 *  bar's text and glyphs turn dark, like the Mac's menu bar on a light
 *  desktop picture. */
const LIGHT_WALLPAPER_THRESHOLD = 0.75;

interface ForegroundApp {
	hwnd: number;
	name: string;
	path: string;
	maximized: boolean;
}

interface TrayApp {
	name: string;
	path: string;
	tray_ids: string[];
	tray_names: string[];
	tray_promoted?: boolean[];
}

interface TrayIcon {
	id: string;
	name: string;
	path: string;
	promoted: boolean;
}

interface NetworkState {
	wifi: boolean;
	wired: boolean;
}

interface BatteryDetails {
	present: boolean;
	percent: number | null;
	plugged_in: boolean;
	charging: boolean;
}

type MenuId = "windows" | "app" | "window" | "overflow";

function WindowsLogo() {
	return (
		<svg width="14" height="14" viewBox="0 0 16 16" aria-hidden="true">
			<rect x="0" y="0" width="7.4" height="7.4" rx="0.6" fill="currentColor" />
			<rect x="8.6" y="0" width="7.4" height="7.4" rx="0.6" fill="currentColor" />
			<rect x="0" y="8.6" width="7.4" height="7.4" rx="0.6" fill="currentColor" />
			<rect x="8.6" y="8.6" width="7.4" height="7.4" rx="0.6" fill="currentColor" />
		</svg>
	);
}

/** A horizontal battery like the Mac's: filled to the charge, red when low. */
function BatteryIcon({ battery }: { battery: BatteryDetails }) {
	const level = Math.max(0, Math.min(100, battery.percent ?? 100));
	const low = level <= 20 && !battery.charging;
	return (
		<svg className="mb-battery-icon" viewBox="0 0 27 13" aria-hidden="true">
			<rect
				x="0.6"
				y="0.6"
				width="22.8"
				height="11.8"
				rx="3.4"
				fill="none"
				stroke="currentColor"
				strokeOpacity="0.55"
				strokeWidth="1.2"
			/>
			<rect
				x="2.2"
				y="2.2"
				width={Math.max(level > 0 ? 1.6 : 0, (19.6 * level) / 100)}
				height="8.6"
				rx="1.9"
				fill={low ? "#ff453a" : "currentColor"}
			/>
			<path d="M24.8 4.4v4.2c.9-.3 1.5-1.1 1.5-2.1s-.6-1.8-1.5-2.1z" fill="currentColor" fillOpacity="0.55" />
			{battery.charging && (
				<path
					d="M13.2 1.4 8.4 7.1h3.3l-1.1 4.5 4.9-5.9h-3.3z"
					fill="#fff"
					stroke="rgba(0, 0, 0, 0.55)"
					strokeWidth="0.7"
					strokeLinejoin="round"
				/>
			)}
		</svg>
	);
}

/**
 * Whether a tray icon is a dark single-colour glyph, like the Mac's template
 * images. Those are drawn white so they read on the wallpaper; coloured app
 * icons keep their colours.
 */
function isDarkGlyph(src: string): Promise<boolean> {
	return new Promise((resolve) => {
		const image = new Image();
		image.onload = () => {
			const size = 24;
			const canvas = document.createElement("canvas");
			canvas.width = size;
			canvas.height = size;
			const context = canvas.getContext("2d");
			if (!context) return resolve(false);
			context.drawImage(image, 0, 0, size, size);
			const data = context.getImageData(0, 0, size, size).data;
			let count = 0;
			let saturation = 0;
			let luminance = 0;
			for (let i = 0; i < data.length; i += 4) {
				if (data[i + 3] < 96) continue;
				const [r, g, b] = [data[i], data[i + 1], data[i + 2]];
				const max = Math.max(r, g, b);
				const min = Math.min(r, g, b);
				saturation += max === 0 ? 0 : (max - min) / max;
				luminance += (0.299 * r + 0.587 * g + 0.114 * b) / 255;
				count++;
			}
			resolve(count > 0 && saturation / count < 0.15 && luminance / count < 0.45);
		};
		image.onerror = () => resolve(false);
		image.src = src;
	});
}

// Tray apps that stay behind the chevron even when Windows shows them in the
// taskbar (compared by executable file name, case-insensitive).
const BAR_HIDDEN_TRAY = new Set(["hnofficecentertray.exe", "pcmanagertray.exe"]);

function shownInBar(icon: TrayIcon): boolean {
	const exe = icon.path.split(/[\\/]/).pop()?.toLowerCase() ?? "";
	return icon.promoted && !BAR_HIDDEN_TRAY.has(exe);
}

function flattenTray(apps: TrayApp[]): TrayIcon[] {
	return apps.flatMap((app) =>
		app.tray_ids.map((id, index) => ({
			id,
			name: app.tray_names[index]?.trim() || app.name,
			path: app.path,
			promoted: app.tray_promoted?.[index] ?? true
		}))
	);
}

function MenuItem({
	children,
	hint,
	onClick,
	danger
}: {
	children: ReactNode;
	hint?: string;
	onClick: () => void;
	danger?: boolean;
}) {
	return (
		<button type="button" className={`mb-menu-item ${danger ? "danger" : ""}`} onClick={onClick}>
			<span>{children}</span>
			{hint && <span className="mb-menu-hint">{hint}</span>}
		</button>
	);
}

export default function MenuBar() {
	const { t } = useTranslation();
	const [foreground, setForeground] = useState<ForegroundApp | null>(null);
	const [openMenu, setOpenMenu] = useState<MenuId | null>(null);
	const [menuX, setMenuX] = useState(0);
	const [confirm, setConfirm] = useState<string | null>(null);
	const [tray, setTray] = useState<TrayIcon[]>([]);
	const [icons, setIcons] = useState<Record<string, string>>({});
	const [battery, setBattery] = useState<BatteryDetails | null>(null);
	const [network, setNetwork] = useState<NetworkState | null>(null);
	const [glyphs, setGlyphs] = useState<Record<string, boolean>>({});
	const [volume, setVolume] = useState(0.5);
	const [muted, setMuted] = useState(false);
	const [now, setNow] = useState(() => new Date());
	const iconRequests = useRef(new Set<string>());

	// The app in front.
	useEffect(() => {
		invoke<ForegroundApp | null>("menubar_foreground")
			.then((app) => app && setForeground(app))
			.catch(() => {});
		// Another app coming to the front means a click outside the bar, so
		// an open menu closes.
		const unlisten = listen<ForegroundApp>("menubar-foreground", (event) => {
			setForeground(event.payload);
			setOpenMenu(null);
		});
		// A press outside the bar, seen by the backend's mouse hook.
		const unlistenDismiss = listen("menubar-dismiss", () => setOpenMenu(null));
		return () => {
			unlisten.then((stop) => stop());
			unlistenDismiss.then((stop) => stop());
		};
	}, []);

	// The wallpaper's brightness under the bar, measured by the backend
	// whenever the wallpaper changes.
	const [wallpaperBrightness, setWallpaperBrightness] = useState<number | null>(null);
	useEffect(() => {
		invoke<number | null>("menubar_wallpaper_brightness")
			.then((brightness) => brightness !== null && setWallpaperBrightness(brightness))
			.catch(() => {});
		const unlisten = listen<number>("menubar-wallpaper", (event) => setWallpaperBrightness(event.payload));
		return () => {
			unlisten.then((stop) => stop());
		};
	}, []);
	const onLightWallpaper = wallpaperBrightness !== null && wallpaperBrightness >= LIGHT_WALLPAPER_THRESHOLD;

	// The window is resized after display changes; the region follows.
	const [, setViewport] = useState(0);
	useEffect(() => {
		const onResize = () => setViewport((n) => n + 1);
		window.addEventListener("resize", onResize);
		return () => window.removeEventListener("resize", onResize);
	}, []);

	// Tray icons, refreshed like the dock's.
	useEffect(() => {
		let stopped = false;
		const load = async () => {
			const apps = await invoke<TrayApp[]>("get_tray_apps").catch(() => null);
			if (stopped || !apps) return;
			const next = flattenTray(apps);
			setTray((prev) => (JSON.stringify(prev) === JSON.stringify(next) ? prev : next));
		};
		load();
		const interval = setInterval(load, 5000);
		return () => {
			stopped = true;
			clearInterval(interval);
		};
	}, []);

	useEffect(() => {
		for (const icon of tray) {
			if (iconRequests.current.has(icon.path)) continue;
			iconRequests.current.add(icon.path);
			invoke<string | null>("get_app_icon", { path: icon.path })
				.then(async (data) => {
					if (!data) return;
					const glyph = await isDarkGlyph(data);
					setGlyphs((prev) => ({ ...prev, [icon.path]: glyph }));
					setIcons((prev) => ({ ...prev, [icon.path]: data }));
				})
				.catch(() => {});
		}
	}, [tray]);

	// Status: battery, network, volume.
	const refreshStatus = useCallback(() => {
		invoke<BatteryDetails>("get_battery_details")
			.then(setBattery)
			.catch(() => {});
		invoke<NetworkState>("menubar_network")
			.then(setNetwork)
			.catch(() => {});
		invoke<{ volume: number; is_muted: boolean }>("get_volume_state")
			.then((state) => {
				setVolume(state.volume);
				setMuted(state.is_muted);
			})
			.catch(() => {});
	}, []);

	useEffect(() => {
		refreshStatus();
		const interval = setInterval(refreshStatus, 5000);
		const unlisten = listen<{ volume: number; is_muted: boolean }>("volume-change", (event) => {
			setVolume(event.payload.volume);
			setMuted(event.payload.is_muted);
		});
		return () => {
			clearInterval(interval);
			unlisten.then((stop) => stop());
		};
	}, [refreshStatus]);

	// Clock, ticking on the minute.
	useEffect(() => {
		let timer: ReturnType<typeof setTimeout>;
		const tick = () => {
			const date = new Date();
			setNow(date);
			timer = setTimeout(tick, 60000 - (date.getSeconds() * 1000 + date.getMilliseconds()) + 50);
		};
		tick();
		return () => clearTimeout(timer);
	}, []);

	const clock = useMemo(() => {
		const day = now.toLocaleDateString(undefined, {
			weekday: "short",
			day: "numeric",
			month: "short"
		});
		const time = now.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
		return `${day}  ${time}`;
	}, [now]);

	// Raised above other windows while a menu is open.
	useEffect(() => {
		invoke("set_menubar_raised", { raised: openMenu !== null }).catch(() => {});
		if (openMenu === null) setConfirm(null);
	}, [openMenu]);

	// The window takes input only over the bar and an open menu. While a menu
	// is open it covers the whole window, so a click beside the menu closes it.
	const sendRegion = useMemo(
		() =>
			createRegionSender((rects) => {
				invoke("set_window_region", { rects, scale: window.devicePixelRatio }).catch(() => {});
			}, 0),
		[]
	);
	useEffect(() => {
		const wanted: RegionRect[] = [{ x: 0, y: 0, width: window.innerWidth, height: BAR_HEIGHT }];
		if (openMenu !== null) {
			wanted.push({ x: 0, y: 0, width: window.innerWidth, height: window.innerHeight });
		}
		wanted.push(...measureElements([[".mb-menu", 12]]));
		sendRegion(wanted);
	});

	const toggleMenu = (id: MenuId, event: React.MouseEvent<HTMLElement>) => {
		const rect = event.currentTarget.getBoundingClientRect();
		setMenuX(id === "overflow" ? window.innerWidth - rect.right : rect.left);
		setOpenMenu((current) => (current === id ? null : id));
	};

	// Moving along the bar with a menu open switches menus, like on macOS.
	const hoverMenu = (id: MenuId, event: React.MouseEvent<HTMLElement>) => {
		if (openMenu === null || openMenu === id) return;
		toggleMenu(id, event);
	};

	const close = () => setOpenMenu(null);
	const run = (action: () => Promise<unknown> | void) => () => {
		close();
		Promise.resolve(action()).catch((error) => console.warn("Menu bar action failed:", error));
	};
	const confirmed = (key: string, action: () => Promise<unknown>) => () => {
		if (confirm !== key) {
			setConfirm(key);
			return;
		}
		run(action)();
	};

	const windowAction = (action: string) =>
		run(() => invoke("menubar_window_action", { hwnd: foreground?.hwnd ?? 0, action }));
	const settingsPage = (page: string) => run(() => invoke("menubar_open_settings_page", { page }));

	const isDesktop = !foreground || foreground.hwnd === 0;
	const appName = foreground?.name || "Explorer";
	const visibleTray = tray.filter(shownInBar);
	const hiddenTray = tray.filter((icon) => !shownInBar(icon));

	const trayButton = (icon: TrayIcon, row: boolean) => (
		<button
			key={icon.id}
			type="button"
			className={row ? "mb-menu-item mb-tray-row" : "mb-item mb-tray"}
			title={row ? undefined : icon.name}
			onClick={run(() => invoke("activate_tray_icon", { trayId: icon.id }))}
			onContextMenu={(event) => {
				event.preventDefault();
				close();
				invoke("show_tray_context_menu", { trayId: icon.id }).catch(() => {});
			}}
		>
			{icons[icon.path] ? (
				<img
					src={icons[icon.path]}
					alt=""
					draggable={false}
					className={glyphs[icon.path] && !row ? "glyph" : undefined}
				/>
			) : (
				<span className="mb-tray-fallback">{icon.name[0]}</span>
			)}
			{row && <span>{icon.name}</span>}
		</button>
	);

	return (
		<div className="mb-root" onMouseDown={(event) => event.target === event.currentTarget && close()}>
			<div className={`mb-bar${onLightWallpaper ? " on-light" : ""}`}>
				<div className="mb-side">
					<button
						type="button"
						className={`mb-item ${openMenu === "windows" ? "open" : ""}`}
						aria-label={t("menubar.windowsMenu")}
						onClick={(e) => toggleMenu("windows", e)}
						onMouseEnter={(e) => hoverMenu("windows", e)}
					>
						<WindowsLogo />
					</button>
					<button
						type="button"
						className={`mb-item mb-app-name ${openMenu === "app" ? "open" : ""}`}
						onClick={(e) => toggleMenu("app", e)}
						onMouseEnter={(e) => hoverMenu("app", e)}
					>
						{appName}
					</button>
					{!isDesktop && (
						<button
							type="button"
							className={`mb-item ${openMenu === "window" ? "open" : ""}`}
							onClick={(e) => toggleMenu("window", e)}
							onMouseEnter={(e) => hoverMenu("window", e)}
						>
							{t("menubar.window")}
						</button>
					)}
					<button
						type="button"
						className="mb-item"
						onClick={run(() => invoke("open_system_action", { action: "settings" }))}
						onMouseEnter={() => openMenu && close()}
					>
						{t("menubar.settings")}
					</button>
					<button
						type="button"
						className="mb-item"
						onClick={run(() => invoke("menubar_open_sticky_notes"))}
						onMouseEnter={() => openMenu && close()}
					>
						{t("menubar.notes")}
					</button>
					<button
						type="button"
						className="mb-item"
						onClick={run(() => invoke("open_system_action", { action: "task-manager" }))}
						onMouseEnter={() => openMenu && close()}
					>
						{t("menubar.taskManager")}
					</button>
				</div>

				<div className="mb-side">
					{hiddenTray.length > 0 && (
						<button
							type="button"
							className={`mb-item ${openMenu === "overflow" ? "open" : ""}`}
							aria-label={t("menubar.moreIcons")}
							onClick={(e) => toggleMenu("overflow", e)}
							onMouseEnter={(e) => hoverMenu("overflow", e)}
						>
							<ChevronDown />
						</button>
					)}
					<button
						type="button"
						className="mb-item"
						aria-label={t("menubar.search")}
						onClick={run(() => invoke("menubar_open_panel", { panel: "search" }))}
						onMouseEnter={() => openMenu && close()}
					>
						<Search />
					</button>
					{visibleTray.map((icon) => trayButton(icon, false))}
					<span className="mb-divider" />
					<button
						type="button"
						className="mb-item mb-status"
						aria-label={t("menubar.controlCenter")}
						onClick={run(() => invoke("menubar_open_panel", { panel: "quick-settings" }))}
					>
						{network?.wifi ? <Wifi /> : network?.wired ? <EthernetPort /> : <WifiOff />}
						{muted || volume === 0 ? <VolumeX /> : <Volume2 />}
						{battery?.present && (
							<>
								{battery.percent !== null && (
									<span className="mb-battery-percent">{battery.percent} %</span>
								)}
								<BatteryIcon battery={battery} />
							</>
						)}
					</button>
					<button
						type="button"
						className="mb-item mb-clock"
						onClick={run(() => invoke("open_notification_center"))}
					>
						{clock}
					</button>
				</div>
			</div>

			{openMenu === "windows" && (
				<div className="mb-menu" style={{ left: menuX }}>
					<MenuItem onClick={settingsPage("about")}>{t("menubar.aboutThisPc")}</MenuItem>
					<div className="mb-menu-sep" />
					<MenuItem onClick={run(() => invoke("open_system_action", { action: "settings" }))}>
						{t("menubar.windowsSettings")}
					</MenuItem>
					<MenuItem onClick={run(() => invoke("open_settings_window"))}>
						{t("menubar.bloomSettings")}
					</MenuItem>
					<MenuItem
						hint="Ctrl+Shift+Esc"
						onClick={run(() => invoke("open_system_action", { action: "task-manager" }))}
					>
						{t("menubar.taskManager")}
					</MenuItem>
					<div className="mb-menu-sep" />
					<MenuItem onClick={run(() => invoke("menubar_power", { action: "sleep" }))}>
						{t("menubar.sleep")}
					</MenuItem>
					<MenuItem
						danger={confirm === "restart"}
						onClick={confirmed("restart", () => invoke("menubar_power", { action: "restart" }))}
					>
						{confirm === "restart" ? t("menubar.confirmRestart") : t("menubar.restart")}
					</MenuItem>
					<MenuItem
						danger={confirm === "shutdown"}
						onClick={confirmed("shutdown", () => invoke("menubar_power", { action: "shutdown" }))}
					>
						{confirm === "shutdown" ? t("menubar.confirmShutdown") : t("menubar.shutDown")}
					</MenuItem>
					<div className="mb-menu-sep" />
					<MenuItem hint="Win+L" onClick={run(() => invoke("menubar_power", { action: "lock" }))}>
						{t("menubar.lock")}
					</MenuItem>
					<MenuItem
						danger={confirm === "sign-out"}
						onClick={confirmed("sign-out", () => invoke("menubar_power", { action: "sign-out" }))}
					>
						{confirm === "sign-out" ? t("menubar.confirmSignOut") : t("menubar.signOut")}
					</MenuItem>
				</div>
			)}

			{openMenu === "app" && (
				<div className="mb-menu" style={{ left: menuX }}>
					<MenuItem
						onClick={run(() =>
							invoke("launch_new_instance", {
								appPath: foreground?.path || "explorer.exe",
								appName
							})
						)}
					>
						{t("menubar.newWindow")}
					</MenuItem>
					{!isDesktop && foreground?.path && (
						<MenuItem
							onClick={run(() => invoke("menubar_show_in_explorer", { path: foreground.path }))}
						>
							{t("menubar.showInExplorer")}
						</MenuItem>
					)}
					{!isDesktop && (
						<>
							<div className="mb-menu-sep" />
							<MenuItem onClick={windowAction("hide-app")}>
								{t("menubar.hideApp", { name: appName })}
							</MenuItem>
							<MenuItem hint="Alt+F4" onClick={windowAction("quit-app")}>
								{t("menubar.quitApp", { name: appName })}
							</MenuItem>
						</>
					)}
				</div>
			)}

			{openMenu === "window" && !isDesktop && (
				<div className="mb-menu" style={{ left: menuX }}>
					<MenuItem onClick={windowAction("minimize")}>{t("menubar.minimize")}</MenuItem>
					<MenuItem onClick={windowAction("maximize")}>
						{foreground?.maximized ? t("menubar.restore") : t("menubar.maximize")}
					</MenuItem>
					<div className="mb-menu-sep" />
					<MenuItem hint="Win+Left" onClick={windowAction("snap-left")}>
						{t("menubar.snapLeft")}
					</MenuItem>
					<MenuItem hint="Win+Right" onClick={windowAction("snap-right")}>
						{t("menubar.snapRight")}
					</MenuItem>
					<div className="mb-menu-sep" />
					<MenuItem onClick={windowAction("close")}>{t("menubar.closeWindow")}</MenuItem>
				</div>
			)}

			{openMenu === "overflow" && (
				<div className="mb-menu" style={{ right: menuX }}>
					{hiddenTray.map((icon) => trayButton(icon, true))}
				</div>
			)}

					</div>
	);
}
