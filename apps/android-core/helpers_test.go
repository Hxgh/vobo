package main

import "testing"

func TestIsLoopbackAddr(t *testing.T) {
	cases := []struct {
		addr string
		want bool
	}{
		{"127.0.0.1:7890", true},
		{"127.0.0.1", true},
		{"[::1]:7890", true},
		{"::1", true},
		{"::ffff:127.0.0.1", true},
		{"[::ffff:127.0.0.1]:443", true},
		{"192.0.2.1:443", false},
		{"example.com:443", false},
		{"", false},
	}
	for _, tc := range cases {
		if got := isLoopbackAddr(tc.addr); got != tc.want {
			t.Errorf("isLoopbackAddr(%q) = %v, want %v", tc.addr, got, tc.want)
		}
	}
}

func TestValidateTunState(t *testing.T) {
	if err := validateTunState(-1, 5, false); err != nil {
		t.Fatalf("expected fresh start to pass, got %v", err)
	}
	if err := validateTunState(5, 6, false); err == nil {
		t.Fatal("expected duplicate start to fail")
	}
	if err := validateTunState(-1, 0, false); err == nil {
		t.Fatal("expected invalid fd start to fail")
	}
	if err := validateTunState(5, -1, true); err != nil {
		t.Fatalf("expected active reload to pass, got %v", err)
	}
	if err := validateTunState(-1, -1, true); err == nil {
		t.Fatal("expected reload without start to fail")
	}
}
