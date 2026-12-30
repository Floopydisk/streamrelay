import fs from 'node:fs';
import path from 'node:path';
import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';

function resolveWorkspaceVersion(): string {
  try {
    const cargoTomlPath = path.resolve(__dirname, '../Cargo.toml');
    const raw = fs.readFileSync(cargoTomlPath, 'utf8');
    const pkgSection = raw.split('[workspace.package]')[1]?.split(/\n\[/)[0] ?? '';
    const match = pkgSection.match(/^version\s*=\s*"([^"]+)"/m);
    if (match?.[1]) {
      return match[1];
    }
  } catch {
    // Fallback to site/package.json when built outside the Rust monorepo root
  }

  const pkg = JSON.parse(
    fs.readFileSync(path.resolve(__dirname, 'package.json'), 'utf8')
  ) as { version?: string };
  return pkg.version ?? '0.1.1';
}

const appVersion = resolveWorkspaceVersion();

export default defineConfig({
  plugins: [react(), tailwindcss()],
  define: {
    __APP_VERSION__: JSON.stringify(appVersion),
  },
  server: {
    port: 3000,
    host: '0.0.0.0',
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
  },
});
