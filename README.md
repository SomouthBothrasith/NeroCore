<div align="center">

<img src="docs/logo.svg" alt="NeroCore logo" width="112">

# NeroCore

**See what uses your RAM on Linux, and get a warning before it runs out.**

[Download](https://github.com/SomouthBothrasith/NeroCore/releases) · [Documentation](docs/README.md) · [Questions and answers](docs/faq.md)

![The dashboard: a large gauge at 51%, the answer "Your computer is fine.", the largest apps and "Where did my RAM go?"](docs/dashboard.png)

</div>

- **One clear answer.** Is my computer fine, and what should I do if not?
- **Real sizes per app.** Memory that the processes of an app share counts once.
- **Memory limits.** Give a big job or an app only a part of your RAM.
- **What happened?** If you turn it on, NeroCore can explain a shortage later, even after a restart.
- **Safe and private.** It closes no app unless you turn that on. Nothing is sent anywhere.

| Memory runs low | What happened? |
| --- | --- |
| ![The dashboard at 91%: "Memory is running low." and what to do next](docs/warning.png) | ![The history explains when memory ran out and which app grew the most](docs/what-happened.png) |

*All apps and numbers in the pictures are made up.*

## Install

Get the file for your system from the [releases page](https://github.com/SomouthBothrasith/NeroCore/releases). NeroCore needs Linux on x86_64.

```sh
sudo apt install ./nerocore_*_amd64.deb     # Ubuntu, Debian
sudo dnf install ./nerocore-*.x86_64.rpm    # Fedora
```

For other systems, unpack the `.tar.gz` file and run `./install.sh` in it, without root. Use only one of these ways. [More about installing, updating and removing](docs/install.md)

## Use

Open **NeroCore** from your application menu, or use the terminal:

```sh
nerocore daemon start                    # start monitoring
nerocore status                          # memory right now
nerocore apps                            # RAM of each app
nerocore run --limit 4G -- make -j12     # run a job with a memory limit
```

If a job reaches its limit, Linux stops it, and unsaved work in it is lost. [All commands](docs/commands.md)

## Good to know

- NeroCore cannot promise that a computer never freezes. See the [known limitations](docs/limitations.md).
- The features that can close apps are off by default. Read [how they work](docs/recovery.md) before you turn them on.
- Something is wrong? Open an [issue](https://github.com/SomouthBothrasith/NeroCore/issues/new/choose) with the text of `nerocore doctor --report`. It leaves out the names of people, apps and files.

[Contribute](CONTRIBUTING.md) · [MIT License](LICENSE)
