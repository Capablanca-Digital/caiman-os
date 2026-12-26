# Shown at login: where the dashboard is.
if [ -t 1 ] && [ -r /etc/caiman/version ]; then
    echo
    echo "Caimanos $(cat /etc/caiman/version)"
    for a in $(ip -4 -o addr show scope global 2>/dev/null | awk '{print $4}' | cut -d/ -f1); do
        case $a in 10.100.*) ;; *) echo "  Dashboard: http://$a:8765" ;; esac
    done
    echo
fi
