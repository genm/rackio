# syntax=docker/dockerfile:1.29
#
# One NAT router image for every router in the lab. Its behaviour is chosen at
# run time by `NAT_MODE` and friends rather than by forking the image, because
# the symmetric-NAT scenarios land on the same container later.

FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c

RUN apt-get update \
    && apt-get install --yes --no-install-recommends \
        iproute2 iptables iputils-ping procps tcpdump \
    && rm -rf /var/lib/apt/lists/*

COPY scripts/nat-lab/container/router-entrypoint.sh /usr/local/bin/router-entrypoint.sh

ENTRYPOINT ["/usr/local/bin/router-entrypoint.sh"]
