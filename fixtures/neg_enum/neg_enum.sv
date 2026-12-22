// A negative enum value (#331): the trace carries ERR as 32 one bits, and the model has
// to give it the same number. The module drives itself, so it needs no testbench.
module neg_enum;
  typedef enum int {IDLE = 0, BUSY, ERR = -1} state_e;
  state_e state;

  initial begin
    $dumpfile("neg_enum.vcd");
    $dumpvars;
    state = IDLE;
    #1 state = BUSY;
    #1 state = ERR;
    #1 $finish;
  end
endmodule
