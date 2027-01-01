import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { resolve } from "path";

const host = process.env.TAURI_DEV_HOST;

// https://vitejs.dev/config/
export default defineConfig(async () => ({
  plugins: [react(), tailwindcss()],

  // The note/summary editor (BlockNote + Mantine) is reached only through a
  // lazy dynamic import, so Vite would otherwise discover and pre-bundle it
  // on the first tab switch, blocking that switch. Pre-bundling it at server
  // start moves that cost out of the interaction.
  optimizeDeps: {
    include: [
      "@blocknote/core",
      "@blocknote/core/locales",
      "@blocknote/react",
      "@blocknote/mantine",
      "@mantine/core",
      "@mantine/hooks",
    ],
  },

  // Path aliases
  resolve: {
    alias: {
      "@": resolve(__dirname, "./src"),
      "@/bindings": resolve(__dirname, "./src/bindings.ts"),
      // Listen business UI lives in the repo-root src/listen tree.
      "@listen": resolve(__dirname, "../src/listen"),
    },
  },

  // Multiple entry points: the main app and the overlay
  build: {
    rollupOptions: {
      input: {
        main: resolve(__dirname, "index.html"),
        overlay: resolve(__dirname, "src/overlay/index.html"),
        statusOverlay: resolve(
          __dirname,
          "src/listen/status-overlay/index.html",
        ),
      },
    },
  },

  // Vite options tailored for Tauri development and only applied in `tauri dev` or `tauri build`
  //
  // 1. prevent vite from obscuring rust errors
  clearScreen: false,
  // 2. tauri expects a fixed port, fail if that port is not available
  // Note: avoid Windows WinNAT/Hyper-V reserved port ranges (they drift across
  // reboots: 1420/5173 got reserved once, then 5800/5801, then 8500/8501);
  // 9300 sits mid-gap
  server: {
    port: 9300,
    strictPort: true,
    host: host || false,
    hmr: host
      ? {
          protocol: "ws",
          host,
          port: 9301,
        }
      : undefined,
    watch: {
      // 3. tell vite to ignore watching `src-tauri`
      ignored: ["**/src-tauri/**"],
    },
  },
}));
