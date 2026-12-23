# NeroCore

NeroCore shows what uses the RAM of your Linux computer and warns you when memory runs low. It closes nothing by itself: features that can close apps are off until you turn them on.

![The dashboard with a large gauge that shows 51% in use, the answer "Your computer is fine.", the largest apps and "Where did my RAM go?"](docs/dashboard.png)

*The apps and numbers in this picture are made up.*

- **Is my computer fine?** One plain sentence says it, and what to do when memory runs low.
- **Where did my RAM go?** Apps, files, Linux itself and what is still available, in one list that adds up.
- **Real sizes per app.** Memory that the processes of an app share counts once.
- **Memory limits.** Run a big job or open an app so that it can use only a part of the RAM.
- **What happened?** If you turn it on, NeroCore can explain a memory shortage later, even after a restart.
- **Private.** Everything stays on your computer. Nothing is sent anywhere.

Version 0.2.0 is for Linux x86_64. NeroCore cannot promise that a computer never freezes. See the [known limitations](docs/limitations.md).

## Install

Get the file for your system from the [releases page](https://github.com/SomouthBothrasith/NeroCore/releases). Choose only one way to install, because [two copies conflict](docs/install.md#use-only-one-copy). Installing starts nothing.

### Ubuntu and Debian

```sh
sudo apt install ./nerocore_0.2.0-1_amd64.deb
```

### Fedora

```sh
sudo dnf install ./nerocore-0.2.0-1.x86_64.rpm
```

### Other Linux systems

The archive installs NeroCore for one user, without root. It needs glibc 2.35 or newer.

```sh
sha256sum -c nerocore-0.2.0-x86_64-unknown-linux-gnu.tar.gz.sha256
tar -xzf nerocore-0.2.0-x86_64-unknown-linux-gnu.tar.gz
cd nerocore-0.2.0-x86_64-unknown-linux-gnu
./install.sh
```

The programs are then in `~/.local/bin`. The installer tells you if you must add this folder to `PATH`. See [install, update and remove](docs/install.md) for the requirements, for building from source and for Windows and macOS, which are experimental and not tested.

## First steps

Open **NeroCore** from your application menu. The first screen explains the app and can start monitoring for you. Or use the terminal:

```sh
nerocore daemon start     # start monitoring
nerocore status           # memory right now
nerocore memory           # where all RAM is
nerocore apps             # how much RAM each app uses
nerocore doctor           # check that everything works
nerocore-gui              # open the desktop app
```

Run a big job with a memory limit, so that it cannot fill the RAM alone:

```sh
nerocore run --limit 4G -- make -j12
```

If the job reaches the limit, Linux stops it, and unsaved work in it is lost. In the desktop app, use **Open app with limit…**.

## Update and remove

Install the newer version in the same way. After a package update, run this as your own user, without `sudo`. Settings and history are kept.

```sh
nerocore-gui --quit; nerocore daemon restart
```

With the archive, stop NeroCore before you run `./install.sh`. See [update](docs/install.md#update) and [remove](docs/install.md#remove).

## Help

Read the [questions and answers](docs/faq.md), for example "Why is my RAM full?" and "Why is there no button to free RAM?".

To report a problem, open an [issue](https://github.com/SomouthBothrasith/NeroCore/issues/new/choose) and add the text of this command. It leaves out names of people, apps, files and folders. Read it before you post it.

```sh
nerocore doctor --report
```

## Documentation

| Topic | Document |
| --- | --- |
| Questions and answers | [docs/faq.md](docs/faq.md) |
| Install, update, go back and remove | [docs/install.md](docs/install.md) |
| Desktop app and tray | [docs/desktop.md](docs/desktop.md) |
| Commands and memory limits for jobs | [docs/commands.md](docs/commands.md) |
| Warnings, history and incident records | [docs/history.md](docs/history.md) |
| Settings file | [docs/configuration.md](docs/configuration.md) |
| Rules, recovery and freeze guard, which can close apps | [docs/recovery.md](docs/recovery.md) |
| Known limitations | [docs/limitations.md](docs/limitations.md) |
| Tested systems and platform support | [docs/platforms.md](docs/platforms.md) |
| How memory pressure is measured | [docs/pressure.md](docs/pressure.md) |
| Architecture, storage and privacy | [docs/architecture.md](docs/architecture.md) |
| Measurements and tests | [docs/validation.md](docs/validation.md) |

To help with testing, follow the 15-minute [testing checklist](docs/testing-checklist.md). To work on NeroCore, read the [contribution guide](CONTRIBUTING.md). NeroCore is licensed under [MIT](LICENSE).
