using System;
using System.Collections;
using System.Collections.Generic;

namespace WebJku
{
    // Accessed only within ServerController's state gate.
    internal sealed class DiagnosticRevisionCache
    {
        private int _port;
        private string _revision;
        private object[] _rows;

        internal void Clear()
        {
            _port = 0;
            _revision = null;
            _rows = null;
        }

        internal string RequestRevision(int port)
        {
            if (port != _port) Clear();
            return _rows == null ? null : _revision;
        }

        private static bool ValidRevision(string value)
        {
            if (string.IsNullOrEmpty(value) || value.Length != 49 || value[32] != '-') return false;
            for (int i = 0; i < value.Length; i++)
                if (i != 32 && !Uri.IsHexDigit(value[i])) return false;
            return true;
        }

        internal bool Merge(int port, string requested, Dictionary<string, object> state)
        {
            if (state == null) return false;
            var revision = Json.Text(state, "diagnostic_revision");
            object value;
            if (state.TryGetValue("diagnostic_events", out value))
            {
                if (!(value is object[]) && !(value is ArrayList)) return false;
                var rows = Json.Array(state, "diagnostic_events");
                _port = port;
                _revision = ValidRevision(revision) ? revision : null;
                _rows = rows;
                state["diagnostic_events"] = rows;
                return true;
            }
            if (port != _port || _rows == null || !ValidRevision(requested) ||
                requested != _revision || revision != _revision) return false;
            state["diagnostic_events"] = _rows;
            return true;
        }
    }
}
