# Ubuntu with a systemd user manager for the user "tester", without a login or a
# display. It has the C library that the releases up to 0.2.0 need.
# test-service.sh uses it.
FROM ubuntu:26.04@sha256:a8417def3fc37c2d8cf513fe69ef871d415a45a27847779fae461c5047710edd
RUN set -e; \
    apt-get update; \
    apt-get install -y --no-install-recommends systemd systemd-sysv dbus-user-session \
        libpam-systemd libdbus-1-3 libgcc-s1; \
    rm -rf /var/lib/apt/lists/*; \
    id -u ubuntu >/dev/null 2>&1 && userdel --remove ubuntu; \
    useradd --create-home --uid 1000 tester; \
    mkdir -p /var/lib/systemd/linger; \
    touch /var/lib/systemd/linger/tester
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
