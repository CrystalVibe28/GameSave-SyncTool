package main

import (
	"strings"
	"testing"

	"savehub/server/internal/server"
)

func TestIsUserQuotaCommand(t *testing.T) {
	okCases := []struct {
		cmd  string
		args []string
	}{
		{"user", []string{"quota", "alice"}},
		{"user", []string{"set-quota", "alice", "10GiB"}},
		{"user", []string{"clear-quota", "alice"}},
	}
	for _, tc := range okCases {
		if !isUserQuotaCommand(tc.cmd, tc.args) {
			t.Errorf("isUserQuotaCommand(%q, %v) = false, want true", tc.cmd, tc.args)
		}
	}

	badCases := []struct {
		cmd  string
		args []string
	}{
		{"serve", nil},
		{"user", nil},
		{"user", []string{"create", "alice"}},
		{"user", []string{"quota"}},
		{"user", []string{"quota", "alice", "extra"}},
		{"user", []string{"set-quota", "alice"}},
		{"user", []string{"set-quota", "alice", "10GiB", "extra"}},
		{"user", []string{"clear-quota"}},
		{"user", []string{"clear-quota", "alice", "extra"}},
	}
	for _, tc := range badCases {
		if isUserQuotaCommand(tc.cmd, tc.args) {
			t.Errorf("isUserQuotaCommand(%q, %v) = true, want false", tc.cmd, tc.args)
		}
	}
}

func TestParseQuotaBytes(t *testing.T) {
	valid := []struct {
		in   string
		want int64
	}{
		{"0", 0},
		{"0GiB", 0},
		{"512", 512},
		{"512B", 512},
		{" 1024b ", 1024},
		{"1K", 1 << 10},
		{"2KiB", 2 << 10},
		{"1KB", 1_000},
		{"5M", 5 << 20},
		{"512MiB", 512 << 20},
		{"500MB", 500_000_000},
		{"10G", 10 << 30},
		{"10gib", 10 << 30},
		{"10GB", 10_000_000_000},
		{"1T", 1 << 40},
		{"2TiB", 2 << 40},
		{"2TB", 2_000_000_000_000},
		{"10 GiB", 10 << 30},
	}
	for _, tc := range valid {
		got, err := parseQuotaBytes(tc.in)
		if err != nil {
			t.Errorf("parseQuotaBytes(%q) unexpected error: %v", tc.in, err)
			continue
		}
		if got != tc.want {
			t.Errorf("parseQuotaBytes(%q) = %d, want %d", tc.in, got, tc.want)
		}
	}

	invalid := []string{
		"",
		"   ",
		"-1",
		"-10GiB",
		"1.5GiB",
		"abc",
		"unlimited",
		"10XB",
		"9999999999TiB",
		"9999999999999999999999999999",
	}
	for _, in := range invalid {
		if got, err := parseQuotaBytes(in); err == nil {
			t.Errorf("parseQuotaBytes(%q) = %d, want error", in, got)
		}
	}
}

func TestValidateUserQuotaCommand(t *testing.T) {
	if err := validateUserQuotaCommand([]string{"quota", "alice"}); err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if err := validateUserQuotaCommand([]string{"set-quota", "alice", "10GiB"}); err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if err := validateUserQuotaCommand([]string{"clear-quota", "alice"}); err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if err := validateUserQuotaCommand([]string{"quota", "   "}); err == nil {
		t.Fatal("blank username accepted")
	}
	if err := validateUserQuotaCommand([]string{"set-quota", "alice", "-5"}); err == nil {
		t.Fatal("negative quota accepted")
	}
}

func TestFormatUserQuota(t *testing.T) {
	unlimited := formatUserQuota(server.UserQuota{Username: "alice", QuotaBytes: nil, QuotaUsedBytes: 1234})
	if !strings.Contains(unlimited, "使用者：alice") || !strings.Contains(unlimited, "儲存配額：無限制") || !strings.Contains(unlimited, "1234 bytes") {
		t.Fatalf("unexpected unlimited output:\n%s", unlimited)
	}

	limit := int64(1048576)
	limited := formatUserQuota(server.UserQuota{Username: "bob", QuotaBytes: &limit, QuotaUsedBytes: 512})
	if !strings.Contains(limited, "使用者：bob") || !strings.Contains(limited, "1048576 bytes") || !strings.Contains(limited, "512 bytes") {
		t.Fatalf("unexpected limited output:\n%s", limited)
	}
}
