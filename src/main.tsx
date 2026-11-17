import React from "react";
import ReactDOM from "react-dom/client";
import { getCurrentWindow } from "@tauri-apps/api/window";
import App from "./App";
import Prompt from "./Prompt";
import Pill from "./Pill";
import Captions from "./Captions";
import "./styles.css";

const label = getCurrentWindow().label;
document.documentElement.dataset.window = label;

const View = label === "prompt" ? Prompt : label === "pill" ? Pill : label === "captions" ? Captions : App;

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <View />
  </React.StrictMode>,
);
