# Security policy

## Reporting a vulnerability

Please don't open a public issue for a security problem.

Report it privately through GitHub instead: on this repository's **Security** tab, choose **Report a vulnerability**. Only the maintainer sees the report.

Please include what you found, how to reproduce it, and which version of `eom` you ran (`eom --version`).

## Supported versions

EO Mini is an early experiment. Only the latest release gets fixes.

## What counts

EO Mini runs coding agents and their test commands on your machine, so the most useful reports are ways to:

- get a secret past the secret scan into a commit, a push, a PR reply or a log;
- run a command or reach a path that the verify sandbox is meant to block;
- make `eom` act on an item, order or decision that isn't the one it was given;
- tamper with a release download so that `eom self-update` accepts it.
