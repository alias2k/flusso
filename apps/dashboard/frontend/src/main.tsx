import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { TooltipProvider } from "@flusso/ui/components/tooltip";
import App from "./App";
import { I18nProvider } from "./i18n";
import "./index.css";

const root = document.getElementById("root");
if (root) {
  createRoot(root).render(
    <StrictMode>
      <I18nProvider>
        <TooltipProvider delayDuration={300}>
          <App />
        </TooltipProvider>
      </I18nProvider>
    </StrictMode>,
  );
}
