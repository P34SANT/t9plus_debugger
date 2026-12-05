package main

import "testing"

func TestMatchingPorts(t *testing.T) {
	text := []byte("Port 01: device\n -> usbip://192.168.2.99:3240/1-1\n" +
		"Port 02: device\n -> usbip://192.168.2.99:3240/1-2\n" +
		"Port 03: device\n -> usbip://192.168.2.99:3240/1-3\n" +
		"Port 04: device\n -> usbip://192.168.2.98:3240/1-1\n")
	if got := matchingPortsForBusID(text, "1-1"); len(got) != 1 || got[0] != 1 {
		t.Fatalf("incorrect 1-1 matching: %v", got)
	}
	if got := matchingPortsForBusID(text, "1-2"); len(got) != 1 || got[0] != 2 {
		t.Fatalf("incorrect 1-2 matching: %v", got)
	}
	if got := matchingPorts(text); len(got) != 3 || got[0] != 1 || got[1] != 2 || got[2] != 3 {
		t.Fatalf("incorrect all-probe matching: %v", got)
	}
	if got := attachedProbeCount(text); got != 3 {
		t.Fatalf("got attached count %d want 3", got)
	}
}

func TestMatchingPortsReportsDuplicates(t *testing.T) {
	text := []byte("Port 01: device\n -> usbip://192.168.2.99:3240/1-1\n" +
		"Port 04: device\n -> usbip://192.168.2.99:3240/1-1\n" +
		"Port 05: device\n -> usbip://192.168.2.99:3240/1-2\n")
	if got := matchingPortsForBusID(text, "1-1"); len(got) != 2 {
		t.Fatalf("duplicates must remain visible: %v", got)
	}
	if got := attachedProbeCount(text); got != 1 {
		t.Fatalf("duplicate 1-1 must not count as clean attach, got %d want 1", got)
	}
}
