# e2e against another .NET SDK

`dotnet` picks the newest SDK it finds, because the repo has no `global.json`. The GitHub
runner image has several SDKs, so CI can run a newer `dotnet watch` than your machine. One
example: SDK 11 handles SIGINT only when stdin is a terminal, so the dotnet adapter plans
`ChildStdin::Terminal` (`crates/timeshare-runtimes/src/dotnet.rs`).

To see which SDKs the runner has, read the "Set up job" step of a run (`gh run view <id> --log`)
for the image name. Then look up the image readme in `actions/runner-images`
(`images/ubuntu/Ubuntu<version>-Readme.md`, line `.NET Core SDK`).

To reproduce locally, install that SDK into a scratch directory. This does not change the
system `dotnet`. The fixtures target `net10.0`, so add the ASP.NET Core 10 runtime:

```sh
d=<scratch dir>
curl -sSL -o "$d/dotnet-install.sh" https://dot.net/v1/dotnet-install.sh
bash "$d/dotnet-install.sh" --version <sdk version> --install-dir "$d/dotnet" --no-path
bash "$d/dotnet-install.sh" --runtime aspnetcore --channel 10.0 --install-dir "$d/dotnet" --no-path
PATH="$d/dotnet:$PATH" DOTNET_ROOT="$d/dotnet" TIMESHARE_E2E=1 \
  cargo nextest run -p timeshare-cli --profile ci --build-jobs 3 -j 2 -E 'binary(e2e_fixtures)'
```

To watch how `dotnet watch` reacts to a signal outside timeshare, start it from Python with
`preexec_fn` that calls `os.setsid()` and resets SIGINT and SIGTERM to `SIG_DFL`. Do not use
`cmd &` in a bash script: a background job of a non-interactive shell starts with SIGINT
ignored, and every .NET process then ignores SIGINT too.
