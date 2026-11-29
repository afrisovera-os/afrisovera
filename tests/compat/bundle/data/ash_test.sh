x=6
y=7
z=$((x * y))
printf "mul=%d\n" "$z"
if [ -f data/greeting.txt ] && [ ! -f data/no_such_file ]; then
  echo "exists=yes"
fi
echo "line1" > /tmp/sh_out.txt
echo "line2" >> /tmp/sh_out.txt
{ read a; read b; echo "$a+$b"; } < /tmp/sh_out.txt
