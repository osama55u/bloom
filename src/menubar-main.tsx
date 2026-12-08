import React from "react";
import ReactDOM from "react-dom/client";
import MenuBar from "./MenuBar";
import { initI18n } from "./i18n";
import "./MenuBar.css";

document.addEventListener("contextmenu", (e) => e.preventDefault());

initI18n();

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
	<React.StrictMode>
		<MenuBar />
	</React.StrictMode>
);
