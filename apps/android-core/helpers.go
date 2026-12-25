package main

import (
	"errors"
	"net"
	"net/netip"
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
