# syntax=docker/dockerfile:1.29
#
# The two off-path services the `direct_only_isolation` scenario needs: a DNS
# resolver and an HTTP server, sitting on the monitored machine's own LAN.
#
# They exist so that "the daemon contacted neither of them" is a result rather
# than an artefact of there being nothing to contact. One image, role chosen at
# run time by `LAB_SERVICE_ROLE`, the same pattern the router image uses.

FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c

# dnsmasq answers the lab's names, busybox serves HTTP and provides nslookup for
# the health check, curl is the HTTP health check, iproute2 reports the
# addresses each container actually got.
RUN apt-get update \
    && apt-get install --yes --no-install-recommends \
        busybox curl dnsmasq iproute2 \
    && rm -rf /var/lib/apt/lists/*

COPY scripts/nat-lab/container/services-entrypoint.sh /usr/local/bin/services-entrypoint.sh

ENTRYPOINT ["/usr/local/bin/services-entrypoint.sh"]
