// Signals whose trace values are no bits (#361): real numbers and an event. The string is
// here to show that Verilator leaves it out of a trace. The module drives itself, so it needs
// no testbench.
module value_kinds;
  real volts;
  realtime stamp;
  string name;
  event done;
  logic [3:0] code;
  logic flag;

  initial begin
`ifdef FST
    $dumpfile("value_kinds.fst");
`else
    $dumpfile("value_kinds.vcd");
`endif
    $dumpvars;
    volts = 0.0;
    stamp = 0;
    name = "idle";
    code = 0;
    flag = 0;
    #1 volts = 1.0;
    code = 1;
    flag = 1;
    #1 volts = 1.5;
    name = "busy";
    ->done;
    #1 volts = 3.0;
    stamp = $realtime;
    #1 volts = -1.25e-12;
    code = 9;
    ->done;
    #1 volts = 1.0e30;
    #1 $finish;
  end
endmodule
