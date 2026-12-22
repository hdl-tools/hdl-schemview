# The Vite/TypeScript frontend — `app/dist`, which the Tauri shell embeds.
#
# Built as its own derivation rather than from inside the Rust build, so a `tsc`
# error or an npm-fetch problem fails here instead of surfacing 20 minutes into a
# webkit link. `tauri.conf.json`'s `beforeBuildCommand: "npm run build"` is
# irrelevant to us: that is a Tauri-CLI concept, and nix/app.nix drives cargo
# directly, so nothing ever shells out to npm mid-build.
{
  lib,
  buildNpmPackage,
  importNpmLock,
  version,
}:

buildNpmPackage {
  pname = "hdl-schemview-frontend";
  inherit version;

  # Only the inputs `tsc && vite build` actually reads. node_modules/, dist/ and
  # src-tauri/target/ are gitignored and so invisible to the flake anyway, but
  # naming the fileset keeps a src-tauri/ edit from invalidating this build.
  src = lib.fileset.toSource {
    root = ../app;
    fileset = lib.fileset.unions [
      ../app/package.json
      ../app/package-lock.json
      ../app/tsconfig.json
      ../app/vite.config.ts
      ../app/index.html
      ../app/src
    ];
  };

  # Fetches each package by the hash in app/package-lock.json. An `npmDepsHash` here
  # would have to be updated after every npm update (#350).
  npmDeps = importNpmLock { npmRoot = ../app; };
  npmConfigHook = importNpmLock.npmConfigHook;

  # package.json: "build": "tsc && vite build". `npm test` (vitest) is deliberately
  # not run — app.yml gates it on every PR, and this output is not a gate
  # (see ADR 0012).
  npmBuildScript = "build";

  installPhase = ''
    runHook preInstall
    mkdir -p $out
    cp -r dist/. $out/
    runHook postInstall
  '';

  meta = {
    description = "hdl-schemview desktop frontend (Vite bundle)";
    license = lib.licenses.mit;
  };
}
