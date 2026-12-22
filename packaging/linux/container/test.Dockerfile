# A clean distribution with the libraries the four programs use, a virtual X
# display and Mesa's software renderer. test-archive.sh passes the base image.
ARG BASE=ubuntu:22.04
FROM $BASE
RUN set -e; \
    if command -v apt-get >/dev/null; then \
        apt-get update; \
        apt-get install -y --no-install-recommends libdbus-1-3 libgcc-s1 \
            libegl1 libgl1 libgl1-mesa-dri libwayland-client0 libwayland-egl1 \
            libx11-6 libx11-xcb1 libxcb1 libxcursor1 libxi6 libxkbcommon0 libxkbcommon-x11-0 \
            libxrender1 xvfb; \
        rm -rf /var/lib/apt/lists/*; \
    else \
        dnf install -y --setopt=install_weak_deps=False dbus-libs libgcc \
            libglvnd-egl libglvnd-glx mesa-dri-drivers libwayland-client libwayland-egl \
            libX11 libX11-xcb libxcb libXcursor libXi libxkbcommon libxkbcommon-x11 \
            libXrender xorg-x11-server-Xvfb tar gzip; \
        dnf clean all; \
    fi; \
    mkdir -p -m 1777 /tmp/.X11-unix
