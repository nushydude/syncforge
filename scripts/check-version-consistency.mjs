import { readPackageVersions } from "./bump-version.mjs";

const { versions } = readPackageVersions(process.cwd());
const missing = Object.entries(versions).filter(([, version]) => !version);
const distinct = new Set(Object.values(versions));

if (missing.length > 0 || distinct.size !== 1) {
  console.error("SyncForge version sources must all exist and match:");
  for (const [file, version] of Object.entries(versions)) {
    console.error(`  ${file}: ${version ?? "missing"}`);
  }
  process.exit(1);
}

console.log(`Version sources match: ${[...distinct][0]}`);
