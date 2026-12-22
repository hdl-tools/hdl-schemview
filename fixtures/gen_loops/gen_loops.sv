// Generate-loop micro-fixture for source -> model resolution (#327).
//
// Every statement below is one click the resolver has to get right: a use inside
// the loop that declares the signal, a use that spells a loop index out, and the
// same two through nested loops, memories, interfaces and instances.
interface lane_if;
  logic       valid;
  logic [3:0] fifo [0:3];
  modport rx (input valid, input fifo);
endinterface

module lane_core (input logic clk, input logic a, lane_if.rx bus, output logic q);
  always_ff @(posedge clk) q <= a & bus.valid;
endmodule

module gen_loops #(
  parameter int DEPTH = 4
) (
  input logic clk,
  input logic we,
  input logic [1:0] addr
);
  for (genvar i = 0; i < 3; i++) begin : g_lane
    logic       state;
    logic [3:0] mem [0:DEPTH-1];
    lane_if     bus ();
    always_ff @(posedge clk) begin
      state <= we;
      if (we) mem[addr] <= 4'(i);
    end
    assign bus.valid = state;
    lane_core core (.clk(clk), .a(state), .bus(bus.rx), .q());

    // An index spelled out inside a loop: a constant and a genvar expression are
    // the same thing to the model, which records only the path they resolved to.
    logic fixed;
    assign fixed = g_lane[0].state;
    if (i > 0) begin : g_chain
      logic prev;
      assign prev = g_lane[i-1].state;
    end
  end

  for (genvar r = 0; r < 2; r++) begin : g_row
    logic en;
    for (genvar c = 0; c < 2 + r; c++) begin : g_col
      logic       cell_q;
      logic [3:0] store [0:3];
      logic       first;
      always_ff @(posedge clk) begin
        cell_q <= en;
        if (we) store[addr] <= 4'(c);
      end
      assign first = g_col[0].cell_q;
      if (c > 0) begin : g_left
        logic left;
        assign left = g_col[c-1].cell_q;
      end
      lane_if ifs [2] ();
      assign ifs[(c+1)-c].valid = en;
    end
  end

  // Outside every loop, a spelled-out index can only be that constant.
  logic lane0, lane1;
  assign lane0 = g_lane[0].state;
  assign lane1 = g_lane[1].bus.valid;
endmodule
