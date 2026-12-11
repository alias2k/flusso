import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import App from "./App";
import { I18nProvider } from "./i18n";
import { TooltipProvider } from "@flusso/ui/components/tooltip";
import "./index.css";

// A page opened as `http://user:password@host/` can't call `fetch`, and its lazy
// chunks load a second copy of the app. The browser keeps the login it was
// given, so the same page opens without it in the URL.
const { username, password, origin, pathname, search, hash } = new URL(document.baseURI);
const loginInUrl = username !== "" || password !== "";
if (loginInUrl) location.replace(origin + pathname + search + hash);

const root = document.getElementById("root");
if (root && !loginInUrl) {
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
