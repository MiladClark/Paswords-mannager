import React from "react";
import ReactDOM from "react-dom/client";
import Assistant from "./Assistant";
import "./assistant.css";

ReactDOM.createRoot(document.getElementById("assistant") as HTMLElement).render(
  <React.StrictMode>
    <Assistant />
  </React.StrictMode>,
);
