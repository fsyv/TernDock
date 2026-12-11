path=$1
prefix=$2
folders_only=$3
limit=$4
pid=$5

case "$path" in
    "~") path=$HOME ;;
    "~/"*) path="$HOME/${path#"~/"}" ;;
    /*) ;;
    *)
        if [ "$pid" -eq 0 ]; then
            pid=$(ps --ppid "$PPID" -o pid= -o comm= 2>/dev/null | awk -v self=$$ '$1!=self && $2~/^(ba|z|fi|k|da)?sh$/{pid=$1}END{print pid}')
            [ -n "$pid" ] || pid=$(ps -e -o pid= -o ppid= -o comm= 2>/dev/null | awk -v pp=$PPID -v self=$$ '$1!=self && $2==pp && $3~/^(ba|z|fi|k|da)?sh$/{pid=$1}END{print pid}')
        fi
        if [ -n "$pid" ] && [ "$pid" -ne 0 ]; then
            cwd=$(readlink "/proc/$pid/cwd" 2>/dev/null)
            [ -z "$cwd" ] || cd "$cwd" 2>/dev/null
        fi
        path="./$path"
        ;;
esac

find "$path" -mindepth 1 -maxdepth 1 -exec sh -c '
    prefix="$1"
    folders_only="$2"
    limit="$3"
    shift 3
    count=0
    for path do
        name=${path##*/}
        lower_name=$(printf "%s" "$name" | tr "[:upper:]" "[:lower:]")
        case "$lower_name" in
            "$prefix"*) ;;
            *) continue ;;
        esac
        [ "$folders_only" -ne 1 ] || [ -d "$path" ] || continue
        if [ -L "$path" ]; then
            type=symlink
        elif [ -d "$path" ]; then
            type=directory
        else
            type=file
        fi
        printf "%s\0%s\0" "$name" "$type"
        count=$((count + 1))
        [ "$count" -lt "$limit" ] || break
    done
' sh "$prefix" "$folders_only" "$limit" {} + 2>/dev/null || true
