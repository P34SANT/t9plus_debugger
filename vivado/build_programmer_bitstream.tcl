#
# build_programmer_bitstream.tcl - Antminer T9+ Triple SWD Programmer Bitstream Builder
#

set script_dir [file normalize [file dirname [info script]]]
set repo_root  [file normalize [file join $script_dir ".."]]
set proj_file  [file normalize [file join $repo_root "build_programmer" "t9_stm32_programmer.xpr"]]

set snapshot [file join $repo_root "build_source_snapshot.json"]
exec python [file join $repo_root "scripts" "check_pinmap.py"]
exec python [file join $repo_root "scripts" "release_manifest.py"] snapshot --root $repo_root --output $snapshot
# Recreate the generated block design: cached projects can lack new cores/ports.
source [file join $script_dir "create_programmer_project.tcl"]

# Add top-level Verilog wrapper
puts "==> Adding top-level Verilog wrapper..."
set top_file [file normalize [file join $script_dir "top_programmer.v"]]
add_files -norecurse $top_file
set_property top top_programmer [current_fileset]
update_compile_order -fileset sources_1

# Add constraints file
puts "==> Adding programmer constraints..."
set xdc_file [file normalize [file join $repo_root "constraints" "t9_programmer.xdc"]]
add_files -fileset constrs_1 -norecurse $xdc_file
set_property target_constrs_file $xdc_file [current_fileset -constrset]

# Refresh BD module references safely
puts "==> Refreshing Block Design module references..."
catch { update_module_reference design_programmer_axi_swd_0_0 }
catch { update_module_reference design_programmer_axi_swd_1_0 }
catch { update_module_reference design_programmer_axi_swd_2_0 }
catch { update_module_reference design_programmer_axi_uart_1_0 }
generate_target all [get_files -quiet "*design_programmer.bd"]
update_compile_order -fileset sources_1

# Single-process synthesis, implementation & bitstream (avoids OOC multi-process hang on Windows)
puts "==> Running Single-Process Synthesis (synth_design)..."
synth_design -top top_programmer -part xc7z010clg400-1
puts "==> Running Optimization (opt_design)..."
opt_design
puts "==> Running Placement (place_design)..."
place_design
puts "==> Running Routing (route_design)..."
route_design

set rpt_dir [file normalize [file join $repo_root "build_programmer" "inproc_reports"]]
file mkdir $rpt_dir
report_timing_summary -file [file join $rpt_dir "timing.rpt"]
report_utilization -file [file join $rpt_dir "utilization.rpt"]
report_io -file [file join $rpt_dir "io.rpt"]
report_drc -file [file join $rpt_dir "drc.rpt"]

set worst_setup [get_timing_paths -delay_type max -max_paths 1]
set worst_hold [get_timing_paths -delay_type min -max_paths 1]
if {[llength $worst_setup] == 0 || [get_property SLACK $worst_setup] < 0 ||
    ([llength $worst_hold] != 0 && [get_property SLACK $worst_hold] < 0)} {
    error "Internal routed timing failed; no release will be packaged"
}

set impl_dir [file normalize [file join $repo_root "build_programmer" "t9_stm32_programmer.runs" "impl_1"]]
file mkdir $impl_dir
set bit_file [file normalize [file join $impl_dir "top_programmer.bit"]]
puts "==> Writing Bitstream ($bit_file)..."
write_bitstream -force $bit_file
set hwh_file [file normalize [file join $repo_root "build_programmer" "t9_stm32_programmer.gen" "sources_1" "bd" "design_programmer" "hw_handoff" "design_programmer.hwh"]]

set dest_bit [file normalize [file join $repo_root "t9_programmer.bit"]]
set dest_hwh [file normalize [file join $repo_root "t9_programmer.hwh"]]

if {[file exists $bit_file]} {
    if {![file exists $hwh_file]} { error "Missing HWH; refusing unmatched release" }
    file copy -force $bit_file $dest_bit
    file copy -force $hwh_file $dest_hwh
    puts ""
    puts "=========================================================================="
    set release_dir [file join $repo_root "releases" [clock format [clock seconds] -format "%Y%m%d-%H%M%S"]]
    exec python [file join $repo_root "scripts" "release_manifest.py"] package \
        --root $repo_root --output $release_dir --snapshot $snapshot --bit $dest_bit --hwh $dest_hwh
    puts " SUCCESS: t9_programmer.bit created successfully! ([file size $dest_bit] bytes)"
    puts "=========================================================================="
} else {
    puts "ERROR: Bitstream file was not created."
    exit 1
}
