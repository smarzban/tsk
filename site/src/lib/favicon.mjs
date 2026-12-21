// Single theme-aware favicon matching public/icon-dark.svg (#E8E4D4) and
// public/icon-light.svg (#111). Inlined as a data URI to eliminate favicon HTTP requests.
export const FAVICON_SVG =
  "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 153 150'>" +
  "<style>g{fill:#E8E4D4}@media(prefers-color-scheme:light){g{fill:#111}}</style>" +
  "<g>" +
  "<rect x='29' width='20' height='64' rx='10'/>" +
  "<rect x='7' y='22' width='64' height='20' rx='10'/>" +
  "<rect x='85' y='30' width='61' height='120' rx='16'/>" +
  "</g></svg>";

export const FAVICON_DATA_URI =
  "data:image/svg+xml," +
  FAVICON_SVG.replace(/%/g, "%25")
    .replace(/#/g, "%23")
    .replace(/</g, "%3C")
    .replace(/>/g, "%3E")
    .replace(/ /g, "%20");
