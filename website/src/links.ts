/** Where the site points. The manual is served from the same root as the site. */
const MANUAL = import.meta.env.BASE_URL.replace(/\/?$/, "/");

export const manual = (path: string): string => `${MANUAL}${path}`;

export const GITHUB = "https://github.com/alias2k/flusso";
export const CRATE = "https://crates.io/crates/flusso-cli";
export const IMAGE = "https://hub.docker.com/r/alias2k/flusso";
