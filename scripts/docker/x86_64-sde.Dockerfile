# The x86_64 guest of scripts/test-x86_64.sh with TESELADB_X86_SDE: Intel's Software Development Emulator (SDE), free
# for any use under the Intel Simplified Software License, runs the test binaries with the instructions of a chip that
# the CPU under it lacks (AVX-512, AVX-VNNI, AVX-VNNI-INT8, AMX). SDE instruments the program with ptrace, which
# qemu-x86_64 does not implement, and its launcher stops under Rosetta, so it runs inside a whole Debian amd64 guest
# of qemu-system-x86_64 (TCG, -cpu max): the first stage is that guest's root, with its kernel, its initrd and SDE; the
# second, the host side that writes the root to a disk and boots it (x86_64-sde-run).
FROM --platform=linux/amd64 debian:trixie-slim AS guest
ARG SDE=sde-external-10.13.1-2026-07-28-lin
ARG SDE_URL=https://downloadmirror.intel.com/924984/sde-external-10.13.1-2026-07-28-lin.tar.xz
ARG SDE_SHA256=94e97d623fec54385686e1e7ba65ebc9941748c05ee451423948334892bf2b50
RUN apt-get update \
    && apt-get install -y --no-install-recommends linux-image-amd64 kmod curl ca-certificates xz-utils \
    && curl -fsSL -o /tmp/sde.tar.xz "$SDE_URL" \
    && echo "$SDE_SHA256  /tmp/sde.tar.xz" | sha256sum -c - \
    && mkdir /sde \
    && tar -xJf /tmp/sde.tar.xz -C /sde --strip-components 1 \
    && test -x /sde/sde64 \
    && rm /tmp/sde.tar.xz \
    && cp /boot/vmlinuz-* /boot/vmlinuz \
    && cp /boot/initrd.img-* /boot/initrd.img \
    && apt-get purge -y curl xz-utils \
    && rm -rf /var/lib/apt/lists/* /usr/share/doc /usr/share/man
COPY x86_64-sde-init /sbin/x86_64-sde-init

FROM debian:trixie-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends qemu-system-x86 e2fsprogs \
    && rm -rf /var/lib/apt/lists/*
COPY --from=guest / /guest/
COPY x86_64-sde-run /usr/local/bin/x86_64-sde-run
