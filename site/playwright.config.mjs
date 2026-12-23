import { existsSync } from "node:fs";
import { defineConfig } from "@playwright/test";
const headlessLinuxCi =
  Boolean(process.env.CI) &&
  process.platform === "linux" &&
  !process.env.DISPLAY &&
  !process.env.PARITY_CHROME;
export default defineConfig({
  testDir: "./parity",
  testMatch: "*.spec.mjs",
  // Specs copy through the OS clipboard, which parallel browsers share on macOS and
  // desktop Linux. Only headless Linux CI gives each browser its own.
  fullyParallel: headlessLinuxCi,
  workers: headlessLinuxCi ? 4 : 1,
  outputDir: "./parity-results",
  reporter: "list",
  use: {
    baseURL: "http://127.0.0.1:4178",
    viewport: { width: 1400, height: 1000 },
    launchOptions: {
      executablePath:
        process.env.PARITY_CHROME ||
        (existsSync(
          "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        )
          ? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
          : undefined),
    },
  },
  webServer: [
    {
      command: "node parity/server.mjs",
      url: "http://127.0.0.1:4178",
      reuseExistingServer: false,
    },
    {
      command: "node parity/preview.mjs",
      url: "http://127.0.0.1:4180",
      reuseExistingServer: false,
    },
  ],
});
