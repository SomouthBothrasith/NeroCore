# AUR packages

The [AUR](https://wiki.archlinux.org/title/Arch_User_Repository) has build instructions for Arch Linux that users write and upload. There are two packages for NeroCore:

| Folder | Package | What it does |
| --- | --- | --- |
| [nerocore](nerocore) | `nerocore` | Compiles the source of a release on the user's computer |
| [nerocore-bin](nerocore-bin) | `nerocore-bin` | Takes the programs from the release archive. Much faster |

Both install the same files under `/usr`, and only one of them can be installed. Installing starts and enables nothing. This folder is the original. The AUR has a copy, which you upload yourself with the steps below. Nothing in this repository uploads it.

Until step 1 below is done, the checksums in both files are zeros and `makepkg` refuses to build them.

## 1. Prepare a release

The release must already be public on GitHub, with the `.tar.gz` archive and its `.sha256` file. The packages need 0.9.0 or newer. On Arch Linux, with VERSION such as `0.9.0`:

```sh
packaging/aur/update.sh VERSION
git diff packaging/aur
```

This downloads the source and the archive, checks them and writes the version, the checksums and the `.SRCINFO` files. Commit the changes to this repository. If you only fix a mistake in a package, raise `pkgrel` by one in its `PKGBUILD` and run the script again with the same version.

To test both packages in a throwaway container before you upload them (needs Docker and about 20 minutes), run this with the release archive. It never installs anything on your computer.

```sh
packaging/aur/test.sh FOLDER/nerocore-VERSION-x86_64-unknown-linux-gnu.tar.gz
```

## 2. Create an account, once

1. Make an SSH key for the AUR. This key proves that an upload comes from you. Choose a passphrase when it asks.

   ```sh
   ssh-keygen -t ed25519 -f ~/.ssh/aur
   ```

   `~/.ssh/aur` is the private key. **Never give it to anyone and never upload it.** Only `~/.ssh/aur.pub` is public.

2. Tell SSH to use it. Add these lines to `~/.ssh/config`:

   ```
   Host aur.archlinux.org
     IdentityFile ~/.ssh/aur
     User aur
   ```

3. Open <https://aur.archlinux.org/register>. Enter a user name of at most 16 characters, which everyone can see, and your email address. Tick **Hide Email Address** if you like. Show the public key with `cat ~/.ssh/aur.pub` and paste that one line into **SSH Public Key**. At the bottom, the page shows a command. Run it in a terminal on Arch Linux and paste its output as the answer. Select **Create**.
4. The AUR sends an email with a link to set your password. You need the password only for the website, not for uploading.
5. Test the connection:

   ```sh
   ssh aur@aur.archlinux.org help
   ```

   The first time, SSH shows a fingerprint. Compare it with the ones on the [AUR home page](https://aur.archlinux.org/) before you type `yes`. A list of commands means that it works. "Permission denied" means that the key is not in **My Account** yet, or that step 2 is missing.

## 3. Upload the first time

Check that nobody took the names in the meantime. Both pages must say "404 - Page Not Found": [nerocore](https://aur.archlinux.org/packages/nerocore), [nerocore-bin](https://aur.archlinux.org/packages/nerocore-bin).

Everything in an AUR upload is public for ever, also the name and the email address in the commit. The two `git config` lines below set them for this folder only, so choose what people may see. In this example, `~/NeroCore` is this repository. Start with `nerocore-bin`, which is quicker to test:

```sh
mkdir -p ~/aur && cd ~/aur
git -c init.defaultBranch=master clone ssh://aur@aur.archlinux.org/nerocore-bin.git
cd nerocore-bin
git config user.name "SomouthBothrasith"
git config user.email "SomouthBothrasith@users.noreply.github.com"
cp ~/NeroCore/packaging/aur/nerocore-bin/{PKGBUILD,.SRCINFO,LICENSE,nerocore-bin.install} .
git add PKGBUILD .SRCINFO LICENSE nerocore-bin.install
git status
git commit -m "Add nerocore-bin VERSION"
git push origin master
```

The warning "You appear to have cloned an empty repository" is expected. `git status` must show only these four files. The push creates the package, and it is public at once.

Do the same for `nerocore`: replace `nerocore-bin` with `nerocore` everywhere, also in the name of the `.install` file. Then open both pages from the start of this step and check the version and the dependencies.

The first time, also tell people. Add this to `docs/install.md` after "Fedora", and `sudo pacman -R nerocore-bin` to "Remove" there. Do not add it before the upload, because the commands would fail.

````markdown
### Arch Linux

The [AUR](https://wiki.archlinux.org/title/Arch_User_Repository) has `nerocore-bin` with the released programs, and `nerocore`, which compiles them on your computer. Install one of them. To update, run `git pull` in that folder first.

```sh
git clone https://aur.archlinux.org/nerocore-bin.git
cd nerocore-bin && makepkg -si
```
````

## 4. Upload a new version

Do step 1 with the new version. Then, for each of the two packages:

```sh
cd ~/aur/nerocore-bin
git pull
cp ~/NeroCore/packaging/aur/nerocore-bin/{PKGBUILD,.SRCINFO,LICENSE,nerocore-bin.install} .
git diff
git add PKGBUILD .SRCINFO LICENSE nerocore-bin.install
git commit -m "Update to VERSION"
git push origin master
```

The AUR sends you an email when someone comments or marks the package as out of date. To remove a package, use **Submit Request** on its page.

## Notes for maintainers

- **Dependencies.** The programs link `dbus`, `glibc` and `libgcc`. The dashboard opens the other libraries while it starts. They are `depends` and not `optdepends`, because pacman does not install optional packages, and then the menu entry would not work. A computer with a desktop usually has all of them. A new library in [check-abi.sh](../linux/check-abi.sh) must be added to both `PKGBUILD` files.
- **namcap** reports no errors. These warnings are expected:
  - "Dependency included, but may not be needed": it cannot see libraries that a program opens while it runs.
  - "Unused shared library ld-linux-x86-64.so.2": the Rust compiler links it into every program.
  - "ELF file is unstripped", `nerocore-bin` only: the programs stay exactly those of the release, with the names of functions for crash reports.
  - "Reference to x86_64 should be changed to $CARCH", `nerocore-bin` only: it is part of the file name of the release, and there is no other.
- **License.** `license` is that of NeroCore, as Arch asks for the license of the packaged project. The licenses of the included crates are in `/usr/share/licenses`. The `LICENSE` file in each folder is something else: it is Arch's 0BSD license for the build instructions, which the AUR recommends.
- **`~/.local`.** A copy from the release archive conflicts with a package. See [Use only one copy](../../docs/install.md#use-only-one-copy).
- Keep the two `.install` files and the end of both `package()` functions the same.
