# Recupero

**Smart scheduling. No cloud. No AI. No subscription.**

Recupero is a self-hosted, resource-efficient calendar assistant. It reads
your tasks, finds time for them in your calendar and reschedules when plans
change. It runs on your own hardware, down to a small single-board computer.

> [!NOTE]
> Recupero is at an early stage. There is no release yet and nothing to
> install. This repository will hold the code, the configuration UI, the
> configuration schema and the deployment files.

## Planned design

- **A standalone worker** written in Rust. It reads tasks (CalDAV to-dos
  first), schedules them and writes the resulting events to your calendar. It
  opens no port apart from a health check.
- **Configuration as a single JSON file**, described by a versioned JSON
  Schema. The worker picks up changes while running and keeps the last valid
  configuration if a new one is invalid.
- **An optional configuration UI** that runs as a separate container and
  writes that file. You can run Recupero without it.
- **Secrets stay out of the configuration**: it only refers to secret files.

## Contributing and support

- Questions and ideas: [Discussions](https://github.com/recupero-app/recupero/discussions)
- Bugs and feature requests: [Issues](https://github.com/recupero-app/recupero/issues)
- [Contributing guidelines](https://github.com/recupero-app/.github/blob/main/CONTRIBUTING.md)
  and [code of conduct](https://github.com/recupero-app/.github/blob/main/CODE_OF_CONDUCT.md)
- Security issues: please follow the
  [security policy](https://github.com/recupero-app/.github/blob/main/SECURITY.md)
  and do not open a public issue.

## Licence

Recupero is licensed under the [MIT Licence](LICENSE).
