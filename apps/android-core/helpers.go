package main

import (
	"errors"
	"fmt"
	"net"
	"net/netip"

	"github.com/metacubex/mihomo/config"
)

func isLoopbackAddr(address string) bool {
	host, _, err := net.SplitHostPort(address)
	if err != nil {
		host = address
	}
	addr, err := netip.ParseAddr(host)
	return err == nil && addr.Unmap().IsLoopback()
}

func validateTunState(activeDupedFd int, tunFd int, reloadOnly bool) error {
	if reloadOnly {
		if activeDupedFd < 0 {
			return errors.New("tun not started")
		}
		return nil
	}
	if tunFd <= 0 || activeDupedFd >= 0 {
		return errors.New("invalid tun state")
	}
	return nil
}

// verifyAndBindDnsProxies ensures every DNS nameserver referencing a proxy group
// (#default or #data-<id>) resolves to an actual configured proxy group and binds
// ProxyAdapter explicitly so mihomo never treats a missing group name as an interface.
func verifyAndBindDnsProxies(cfg *config.Config) error {
	if cfg == nil {
		return errors.New("nil config")
	}
	for i := range cfg.DNS.NameServer {
		ns := &cfg.DNS.NameServer[i]
		if ns.ProxyName == "" {
			continue
		}
		proxy, ok := cfg.Proxies[ns.ProxyName]
		if !ok || proxy == nil {
			return fmt.Errorf("missing dns proxy group: %s", ns.ProxyName)
		}
		ns.ProxyAdapter = proxy
	}
	return nil
}
