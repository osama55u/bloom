import { Volume2, Sun, ArrowLeftToLine, ArrowRightToLine, PanelTop, MessageSquare } from "lucide-react";
import { SettingRow } from "./SettingRow";
import { t, useTranslation } from "../i18n";

interface OverlaysTabProps {
	volumeOverlayEnabled: boolean;
	toggleVolumeOverlay: () => void;
	volumeEdgeEnabled: boolean;
	toggleVolumeEdge: () => void;
	brightnessOverlayEnabled: boolean;
	toggleBrightnessOverlay: () => void;
	brightnessEdgeEnabled: boolean;
	toggleBrightnessEdge: () => void;
	hudInNotch: boolean;
	toggleHudInNotch: () => void;
	notificationsInNotch: boolean;
	toggleNotificationsInNotch: () => void;
}

export function OverlaysTab({
	volumeOverlayEnabled,
	toggleVolumeOverlay,
	volumeEdgeEnabled,
	toggleVolumeEdge,
	brightnessOverlayEnabled,
	toggleBrightnessOverlay,
	brightnessEdgeEnabled,
	toggleBrightnessEdge,
	hudInNotch,
	toggleHudInNotch,
	notificationsInNotch,
	toggleNotificationsInNotch
}: OverlaysTabProps) {
	useTranslation();

	return (
		<>
			<div className="setting-group-label">{t("settings.groups.overlays")}</div>
			<div className="setting-group">
				<SettingRow
					icon={PanelTop}
					label={t("settings.overlays.hudInNotch")}
					desc={t("settings.overlays.hudInNotchDesc")}
				>
					<label className="toggle-switch">
						<input type="checkbox" checked={hudInNotch} onChange={toggleHudInNotch} />
						<span className="slider"></span>
					</label>
				</SettingRow>

				<SettingRow
					icon={MessageSquare}
					label={t("settings.overlays.notificationsInNotch")}
					desc={t("settings.overlays.notificationsInNotchDesc")}
				>
					<label className="toggle-switch">
						<input
							type="checkbox"
							checked={notificationsInNotch}
							onChange={toggleNotificationsInNotch}
						/>
						<span className="slider"></span>
					</label>
				</SettingRow>

				<SettingRow
					previewId="volume-hud"
					icon={Volume2}
					label={t("settings.overlays.volume")}
					desc={t("settings.overlays.volumeDesc")}
				>
					<label className="toggle-switch">
						<input type="checkbox" checked={volumeOverlayEnabled} onChange={toggleVolumeOverlay} />
						<span className="slider"></span>
					</label>
				</SettingRow>

				{volumeOverlayEnabled && (
					<SettingRow
						previewId="volume-edge-hover"
						icon={ArrowLeftToLine}
						label={t("settings.overlays.volumeEdge")}
						desc={t("settings.overlays.volumeEdgeDesc")}
					>
						<label className="toggle-switch">
							<input type="checkbox" checked={volumeEdgeEnabled} onChange={toggleVolumeEdge} />
							<span className="slider"></span>
						</label>
					</SettingRow>
				)}

				<SettingRow
					previewId="brightness-hud"
					icon={Sun}
					label={t("settings.overlays.brightness")}
					desc={t("settings.overlays.brightnessDesc")}
				>
					<label className="toggle-switch">
						<input
							type="checkbox"
							checked={brightnessOverlayEnabled}
							onChange={toggleBrightnessOverlay}
						/>
						<span className="slider"></span>
					</label>
				</SettingRow>

				{brightnessOverlayEnabled && (
					<SettingRow
						previewId="brightness-edge-hover"
						icon={ArrowRightToLine}
						label={t("settings.overlays.brightnessEdge")}
						desc={t("settings.overlays.brightnessEdgeDesc")}
						divider={false}
					>
						<label className="toggle-switch">
							<input
								type="checkbox"
								checked={brightnessEdgeEnabled}
								onChange={toggleBrightnessEdge}
							/>
							<span className="slider"></span>
						</label>
					</SettingRow>
				)}
			</div>
		</>
	);
}
