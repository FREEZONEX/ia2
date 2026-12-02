const flowPrototypeFixture = {
  "screen": {
    "schema": "ia2-hmi-flow-p0",
    "project": "operation_smoke",
    "screen": "cycle",
    "title": "联动循环操作台",
    "layout": {
      "kind": "flow",
      "order": [
        "cycle_operation",
        "cycle_readback",
        "cycle_trend",
        "cycle_process",
        "cycle_evidence"
      ]
    },
    "navigation": [
      {
        "id": "nav_operation",
        "type": "nav",
        "label": "操作",
        "target": "cycle_operation"
      },
      {
        "id": "nav_readback",
        "type": "nav",
        "label": "回读",
        "target": "cycle_readback"
      },
      {
        "id": "nav_trend",
        "type": "nav",
        "label": "趋势",
        "target": "cycle_trend"
      },
      {
        "id": "nav_process",
        "type": "nav",
        "label": "工艺图",
        "target": "cycle_process"
      },
      {
        "id": "nav_evidence",
        "type": "nav",
        "label": "回执",
        "target": "cycle_evidence"
      }
    ],
    "alarms": {
      "id": "alarms",
      "type": "alarmbar",
      "items": [
        {
          "id": "SEQ_INTERLOCK",
          "label": "联动循环保护联锁与反馈链路待核验，请检查后续工序的许可状态",
          "severity": "待核验"
        },
        {
          "id": "RETURN_FEEDBACK_TIMEOUT_EXTENDED",
          "label": "Return feedback supervision timeout at the downstream station",
          "severity": "超时"
        }
      ]
    },
    "nodes": {
      "cycle_operation": {
        "type": "operation",
        "group": "cycle",
        "label": "循环操作",
        "fieldLabels": {
          "speed": "联动轴目标转速设定值",
          "ramp": "加速斜坡时间",
          "hold": "稳态保持时间"
        },
        "draft": {
          "speed": "12.5",
          "ramp": "0.20",
          "hold": "1.50"
        },
        "action": {
          "check": {
            "label": "检查参数",
            "confirm": false
          },
          "commit": {
            "label": "提交参数",
            "confirm": true
          },
          "start": {
            "label": "启动循环",
            "confirm": false
          },
          "stop": {
            "label": "请求停止",
            "confirm": false
          }
        }
      },
      "cycle_readback": {
        "type": "group",
        "label": "PLC 回读",
        "children": [
          {
            "id": "accepted_speed",
            "type": "value",
            "label": "已接受转速",
            "unit": "rpm",
            "bind": {
              "value": "plc_readback.encoded.speed"
            },
            "countsPerUnit": "speed"
          },
          {
            "id": "accepted_version",
            "type": "value",
            "label": "回读版本",
            "unit": "",
            "bind": {
              "value": "plc_readback.accepted_version"
            }
          },
          {
            "id": "observed_scan",
            "type": "value",
            "label": "观测扫描",
            "unit": "",
            "bind": {
              "value": "observed_scan"
            }
          }
        ]
      },
      "cycle_trend": {
        "type": "trend",
        "label": "循环转速趋势",
        "unit": "rpm",
        "stepSeconds": 3,
        "series": [
          {
            "id": "speed_setpoint",
            "label": "联动目标转速设定值",
            "bind": "demo.speed_setpoint",
            "style": "setpoint",
            "values": [
              0,
              0,
              0,
              4,
              8,
              12.5,
              12.5,
              12.5,
              12.5,
              12.5,
              12.5,
              12.5,
              16,
              18,
              18,
              18,
              18,
              18,
              12.5,
              12.5,
              12.5
            ]
          },
          {
            "id": "speed_feedback",
            "label": "Downstream axis speed feedback",
            "bind": "demo.speed_feedback",
            "style": "feedback",
            "values": [
              0,
              0,
              0.2,
              2.1,
              5.7,
              9.4,
              11.8,
              12.1,
              12.6,
              12.4,
              12.5,
              12.4,
              13.2,
              15.9,
              18.1,
              17.9,
              18,
              17.8,
              15.4,
              13.1,
              12.7
            ]
          }
        ]
      },
      "cycle_process": {
        "type": "group",
        "label": "局部工艺图",
        "layout": "spatial",
        "grid": {
          "w": 560,
          "h": 244,
          "minScale": 0.8
        },
        "children": [
          {
            "id": "link_input",
            "type": "shape",
            "variant": "pipe",
            "x": 52,
            "y": 105,
            "w": 446,
            "h": 4
          },
          {
            "id": "link_return",
            "type": "shape",
            "variant": "pipe",
            "x": 52,
            "y": 165,
            "w": 446,
            "h": 4
          },
          {
            "id": "link_left",
            "type": "shape",
            "variant": "pipe",
            "x": 52,
            "y": 105,
            "w": 4,
            "h": 64
          },
          {
            "id": "link_right",
            "type": "shape",
            "variant": "pipe",
            "x": 494,
            "y": 105,
            "w": 4,
            "h": 64
          },
          {
            "id": "process_inlet",
            "type": "text",
            "label": "联动输入",
            "x": 28,
            "y": 47,
            "w": 90,
            "h": 28
          },
          {
            "id": "process_return",
            "type": "text",
            "label": "反馈联线",
            "x": 318,
            "y": 207,
            "w": 122,
            "h": 28
          },
          {
            "id": "axis_a",
            "type": "symbol",
            "symbol": "axis",
            "label": "模拟轴 A",
            "x": 114,
            "y": 78,
            "w": 102,
            "h": 114
          },
          {
            "id": "axis_b",
            "type": "symbol",
            "symbol": "axis",
            "label": "模拟轴 B",
            "x": 278,
            "y": 78,
            "w": 102,
            "h": 114
          },
          {
            "id": "pilot",
            "type": "button",
            "label": "切换指示灯",
            "x": 456,
            "y": 77,
            "w": 92,
            "h": 62,
            "bind": {
              "on": {
                "variable": "pilot"
              }
            },
            "action": {
              "tap": {
                "kind": "toggle",
                "variable": "pilot",
                "confirm": false
              }
            }
          }
        ]
      },
      "cycle_evidence": {
        "type": "archive",
        "label": "回执与请求"
      }
    }
  },
  "archive": {
    "view": {
      "target": {
        "group": "cycle",
        "instance": "60eadd07-af6b-499a-a7f3-5ba7a10aa815",
        "project": "operation_smoke",
        "rules_version": "7d39267aacb9a732f5ed822c8f1c99bd4b03e15f8ac5192e80d3b1c50fafbee5"
      },
      "fields": [
        {
          "counts_per_unit": 1000,
          "id": "speed",
          "label": "Speed",
          "max_encoded": 120000,
          "min_encoded": 1000,
          "unit": "rpm"
        },
        {
          "counts_per_unit": 100,
          "id": "ramp",
          "label": "Ramp",
          "max_encoded": 100,
          "min_encoded": 10,
          "unit": "s"
        },
        {
          "counts_per_unit": 100,
          "id": "hold",
          "label": "Hold",
          "max_encoded": 225,
          "min_encoded": 10,
          "unit": "s"
        }
      ],
      "api_version": 1
    },
    "head": "df78599b71c288d69431f674e0296585917e48f0",
    "tree": "8039cfb1337e6d31a21099b16c37b25d73badd04",
    "capturedAt": "2026-12-02T16:01:53.119+08:00",
    "samples": [
      {
        "sample": "accepted",
        "kind": "commit",
        "status": "accepted",
        "detail": "PLC accepted the version and all fields matched.",
        "operation_id": "93604274-0e9c-4ff0-b8d1-30d418dd79ad",
        "origin": "hmi",
        "owner": "Operator panel",
        "parameter_version": 1,
        "parameters": {
          "encoded": {
            "hold": 150,
            "ramp": 20,
            "speed": 12500
          },
          "values": {
            "hold": "1.50",
            "ramp": "0.20",
            "speed": "12.5"
          }
        },
        "issued_scan": 98,
        "observed_scan": 98,
        "stop_sequence": null,
        "target": {
          "group": "cycle",
          "instance": "60eadd07-af6b-499a-a7f3-5ba7a10aa815",
          "project": "operation_smoke",
          "rules_version": "7d39267aacb9a732f5ed822c8f1c99bd4b03e15f8ac5192e80d3b1c50fafbee5"
        },
        "plc_readback": {
          "accepted_version": 1,
          "encoded": {
            "hold": 150,
            "ramp": 20,
            "speed": 12500
          },
          "run_state": 0,
          "run_version": 0,
          "stop_feedback": true,
          "stop_seen": 0
        },
        "evidence": {
          "cli_final_receipt": {
            "time": "2026-12-02T16:01:46.039+08:00",
            "line": 14
          }
        }
      },
      {
        "sample": "completed",
        "kind": "start",
        "status": "completed",
        "detail": "PLC reported completion.",
        "operation_id": "f9640437-cbd4-4ebe-8f33-e82f8bbae419",
        "origin": "hmi",
        "owner": "Operator panel",
        "parameter_version": 1,
        "parameters": {
          "encoded": {
            "hold": 150,
            "ramp": 20,
            "speed": 12500
          },
          "values": {
            "hold": "1.50",
            "ramp": "0.20",
            "speed": "12.5"
          }
        },
        "issued_scan": 113,
        "observed_scan": 283,
        "stop_sequence": null,
        "target": {
          "group": "cycle",
          "instance": "60eadd07-af6b-499a-a7f3-5ba7a10aa815",
          "project": "operation_smoke",
          "rules_version": "7d39267aacb9a732f5ed822c8f1c99bd4b03e15f8ac5192e80d3b1c50fafbee5"
        },
        "plc_readback": {
          "accepted_version": 1,
          "encoded": {
            "hold": 150,
            "ramp": 20,
            "speed": 12500
          },
          "run_state": 2,
          "run_version": 1,
          "stop_feedback": true,
          "stop_seen": 0
        },
        "evidence": {
          "cli_final_receipt": {
            "time": "2026-12-02T16:01:47.885+08:00",
            "line": 76
          }
        }
      },
      {
        "sample": "protected",
        "kind": "start",
        "status": "protection_stopped",
        "detail": "PLC reported a protection stop.",
        "operation_id": "2cc6c56c-aa21-418e-a67c-894860daa2ee",
        "origin": "cs",
        "owner": "CLI operator",
        "parameter_version": 2,
        "parameters": {
          "encoded": {
            "hold": 190,
            "ramp": 35,
            "speed": 22000
          },
          "values": {
            "hold": "1.90",
            "ramp": "0.35",
            "speed": "22"
          }
        },
        "issued_scan": 305,
        "observed_scan": 309,
        "stop_sequence": null,
        "target": {
          "group": "cycle",
          "instance": "60eadd07-af6b-499a-a7f3-5ba7a10aa815",
          "project": "operation_smoke",
          "rules_version": "7d39267aacb9a732f5ed822c8f1c99bd4b03e15f8ac5192e80d3b1c50fafbee5"
        },
        "plc_readback": {
          "accepted_version": 2,
          "encoded": {
            "hold": 190,
            "ramp": 35,
            "speed": 22000
          },
          "run_state": 3,
          "run_version": 2,
          "stop_feedback": true,
          "stop_seen": 0
        },
        "evidence": {
          "cli_final_receipt": {
            "time": "2026-12-02T16:01:48.123+08:00",
            "line": 91
          }
        }
      },
      {
        "sample": "stop_unconfirmed",
        "kind": "stop",
        "status": "stop_unconfirmed",
        "detail": "Stop timed out without a matching PLC sequence and qualified stop feedback.",
        "operation_id": "00b201db-955b-4aad-b787-8f9aab8abe16",
        "origin": "hmi",
        "owner": null,
        "parameter_version": null,
        "parameters": null,
        "issued_scan": 323,
        "observed_scan": null,
        "stop_sequence": 1,
        "target": {
          "group": "cycle",
          "instance": "60eadd07-af6b-499a-a7f3-5ba7a10aa815",
          "project": "operation_smoke",
          "rules_version": "7d39267aacb9a732f5ed822c8f1c99bd4b03e15f8ac5192e80d3b1c50fafbee5"
        },
        "plc_readback": null,
        "evidence": {
          "cli_final_receipt": {
            "time": "2026-12-02T16:01:48.914+08:00",
            "line": 119
          }
        }
      },
      {
        "sample": "stop_confirmed",
        "kind": "stop",
        "status": "stop_confirmed",
        "detail": "PLC echoed this Stop and reported qualified stop feedback.",
        "operation_id": "9082a1d1-f3d1-4b5d-8b24-e4149c2092e9",
        "origin": "hmi",
        "owner": null,
        "parameter_version": null,
        "parameters": null,
        "issued_scan": 423,
        "observed_scan": 423,
        "stop_sequence": 2,
        "target": {
          "group": "cycle",
          "instance": "60eadd07-af6b-499a-a7f3-5ba7a10aa815",
          "project": "operation_smoke",
          "rules_version": "7d39267aacb9a732f5ed822c8f1c99bd4b03e15f8ac5192e80d3b1c50fafbee5"
        },
        "plc_readback": {
          "accepted_version": 2,
          "encoded": {
            "hold": 190,
            "ramp": 35,
            "speed": 22000
          },
          "run_state": 3,
          "run_version": 2,
          "stop_feedback": true,
          "stop_seen": 2
        },
        "evidence": {
          "cli_final_receipt": {
            "time": "2026-12-02T16:01:49.288+08:00",
            "line": 125
          }
        }
      },
      {
        "sample": "recovered",
        "kind": "start",
        "status": "completed",
        "detail": "PLC reported completion.",
        "operation_id": "a32e292e-377d-42a5-8883-645ef528ad85",
        "origin": "hmi",
        "owner": "Operator panel",
        "parameter_version": 3,
        "parameters": {
          "encoded": {
            "hold": 55,
            "ramp": 20,
            "speed": 11000
          },
          "values": {
            "hold": "0.55",
            "ramp": "0.20",
            "speed": "11"
          }
        },
        "issued_scan": 510,
        "observed_scan": 585,
        "stop_sequence": null,
        "target": {
          "group": "cycle",
          "instance": "60eadd07-af6b-499a-a7f3-5ba7a10aa815",
          "project": "operation_smoke",
          "rules_version": "7d39267aacb9a732f5ed822c8f1c99bd4b03e15f8ac5192e80d3b1c50fafbee5"
        },
        "plc_readback": {
          "accepted_version": 3,
          "encoded": {
            "hold": 55,
            "ramp": 20,
            "speed": 11000
          },
          "run_state": 2,
          "run_version": 3,
          "stop_feedback": true,
          "stop_seen": 3
        },
        "evidence": {
          "cli_final_receipt": {
            "time": "2026-12-02T16:01:50.890+08:00",
            "line": 161
          }
        }
      },
      {
        "sample": "interrupted",
        "kind": "start",
        "status": "operator_stopped",
        "detail": "PLC reported an operator stop.",
        "operation_id": "d1f66f64-f741-4f17-8660-06cf76bfb516",
        "origin": "hmi",
        "owner": "Operator panel",
        "parameter_version": 4,
        "parameters": {
          "encoded": {
            "hold": 190,
            "ramp": 40,
            "speed": 20000
          },
          "values": {
            "hold": "1.90",
            "ramp": "0.40",
            "speed": "20"
          }
        },
        "issued_scan": 747,
        "observed_scan": 750,
        "stop_sequence": null,
        "target": {
          "group": "cycle",
          "instance": "60eadd07-af6b-499a-a7f3-5ba7a10aa815",
          "project": "operation_smoke",
          "rules_version": "7d39267aacb9a732f5ed822c8f1c99bd4b03e15f8ac5192e80d3b1c50fafbee5"
        },
        "plc_readback": {
          "accepted_version": 4,
          "encoded": {
            "hold": 190,
            "ramp": 40,
            "speed": 20000
          },
          "run_state": 4,
          "run_version": 4,
          "stop_feedback": true,
          "stop_seen": 4
        },
        "evidence": {
          "cli_final_receipt": {
            "time": "2026-12-02T16:01:52.561+08:00",
            "line": 173
          }
        }
      },
      {
        "sample": "explicit_stop",
        "kind": "stop",
        "status": "stop_confirmed",
        "detail": "PLC echoed this Stop and reported qualified stop feedback.",
        "operation_id": "3881850f-ffdb-41a1-9209-31a0ba10f7a9",
        "origin": "cs",
        "owner": "Operator panel",
        "parameter_version": null,
        "parameters": null,
        "issued_scan": 750,
        "observed_scan": 750,
        "stop_sequence": 4,
        "target": {
          "group": "cycle",
          "instance": "60eadd07-af6b-499a-a7f3-5ba7a10aa815",
          "project": "operation_smoke",
          "rules_version": "7d39267aacb9a732f5ed822c8f1c99bd4b03e15f8ac5192e80d3b1c50fafbee5"
        },
        "plc_readback": {
          "accepted_version": 4,
          "encoded": {
            "hold": 190,
            "ramp": 40,
            "speed": 20000
          },
          "run_state": 4,
          "run_version": 4,
          "stop_feedback": true,
          "stop_seen": 4
        },
        "evidence": {
          "cli_final_receipt": {
            "time": "2026-12-02T16:01:52.557+08:00",
            "line": 172
          }
        }
      }
    ]
  }
};
